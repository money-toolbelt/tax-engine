//! The December 31 value from synthetic captures
//! (`tests/fixtures/positions/{rhd,m1f}-ira-snapshot.json`): rhd's
//! traditional IRA holds 12,000 beside a 3,000 Roth IRA and a 5,000 taxable
//! account; m1f's traditional IRA holds 8,000 beside a 2,000 Roth IRA and
//! an 8,000 taxable account.

use super::*;
use crate::store::Owner;
use serde_json::json;

const TODAY: &str = "2026-10-26";

pub(crate) fn fixture(text: &str, as_of: &str) -> Value {
    let mut snap: Value = serde_json::from_str(text).expect("fixture parses");
    snap["as_of"] = json!(as_of);
    snap
}

pub(crate) fn rhd(as_of: &str) -> Value {
    fixture(
        include_str!("../../tests/fixtures/positions/rhd-ira-snapshot.json"),
        as_of,
    )
}

pub(crate) fn m1f(as_of: &str) -> Value {
    fixture(
        include_str!("../../tests/fixtures/positions/m1f-ira-snapshot.json"),
        as_of,
    )
}

pub(crate) fn designate(provider: &str, account: &str, owner: IraOwner) -> IraAccountDesignation {
    IraAccountDesignation {
        provider: provider.into(),
        account: account.into(),
        owner,
        label: None,
    }
}

pub(crate) fn entity(cli: &str, owner: Option<Owner>, status: &str) -> Entity {
    Entity {
        id: format!("{cli}-entity"),
        name: cli.into(),
        kind: "brokerage".into(),
        expected_forms: vec![],
        aliases: vec![],
        exclude_tokens: vec![],
        status: status.into(),
        years_seen: vec![],
        source_cli: Some(cli.into()),
        source_profile: None,
        former_source_profiles: Vec::new(),
        notes: None,
        ein: None,
        owner,
        taxpayer_share: None,
        property: None,
        account: None,
    }
}

fn run(
    snaps: &[Value],
    married: bool,
    designations: &[IraAccountDesignation],
    entities: &[Entity],
) -> Derivation {
    derive(&Inputs {
        year: 2026,
        snapshots: snaps,
        entities,
        today: TODAY,
        married,
        designations,
        unreadable: &[],
        passed_over: &[],
    })
}

fn d(dollars: i64) -> Amount {
    Amount::from_dollars(dollars)
}

/// A refusal's causes, joined; any other result fails the test.
fn refused(r: Result<OwnerValue, OwnerValueError>) -> String {
    match r {
        Err(OwnerValueError::Refused(causes)) => causes.join("; "),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn not_derived(r: Result<OwnerValue, OwnerValueError>) -> bool {
    matches!(r, Err(OwnerValueError::NotDerived(_)))
}

/// Live captures: each one's figures are as of its pull.
fn live(dates: &[&str]) -> Vec<Candidate> {
    dates.iter().map(|d| Candidate::read(d, d)).collect()
}

/// Captures as `(directory date, figures' date)`.
fn offline(dates: &[(&str, &str)]) -> Vec<Candidate> {
    dates
        .iter()
        .map(|(dir, data)| Candidate::read(dir, data))
        .collect()
}

#[test]
fn the_capture_on_or_after_december_31_wins_else_the_latest_before() {
    let dates = |ds: &[&str]| live(ds);
    let all = dates(&["2026-06-01", "2027-02-01", "2026-12-31", "2027-01-04"]);
    assert_eq!(pick(&all, 2026), Some(("2026-12-31", Reading::YearEnd)));
    let after = dates(&["2027-02-01", "2027-01-04", "2026-10-20"]);
    assert_eq!(pick(&after, 2026), Some(("2027-01-04", Reading::YearEnd)));
    let before = dates(&["2026-06-01", "2026-10-20"]);
    assert_eq!(
        pick(&before, 2026),
        Some(("2026-10-20", Reading::Provisional))
    );
    // An earlier year's capture months later stands in only provisionally.
    assert_eq!(
        pick(&before, 2025),
        Some(("2026-06-01", Reading::Provisional))
    );
    assert_eq!(pick(&[], 2026), None);
}

#[test]
fn a_capture_before_year_end_is_provisional_and_counts_the_traditional_ira_only() {
    let d_ = run(&[rhd("2026-10-20")], false, &[], &[]);
    let v = d_.owner_value(IraOwner::Taxpayer).expect("derived");
    // The 12,000 traditional IRA; the Roth IRA and the taxable account are out.
    assert_eq!(v.total, d(12_000));
    assert_eq!(v.reading, Reading::Provisional);
    assert_eq!(v.as_of, "2026-10-20");
    assert_eq!(
        v.captures,
        BTreeMap::from([("rhd".into(), "2026-10-20".into())])
    );
    let placed: Vec<&str> = d_.components[0]
        .accounts
        .iter()
        .map(|a| a.placement.as_str())
        .collect();
    assert_eq!(
        placed,
        ["not an IRA", "traditional IRA", "Roth IRA (not in line 6)"]
    );
    assert_eq!(
        d_.components[0].accounts[1].placement,
        Placement::Ira {
            owner: IraOwner::Taxpayer,
            by: Attribution::OnePerson
        }
    );
    // Nobody else's.
    assert!(not_derived(d_.owner_value(IraOwner::Spouse)));
}

#[test]
fn a_capture_after_december_31_is_the_year_end_reading() {
    let v = run(&[rhd("2027-01-04")], false, &[], &[])
        .owner_value(IraOwner::Taxpayer)
        .unwrap();
    assert_eq!((v.total, v.reading), (d(12_000), Reading::YearEnd));
}

#[test]
fn two_providers_iras_sum_dated_by_the_older_capture() {
    let d_ = run(&[rhd("2027-01-04"), m1f("2026-12-31")], false, &[], &[]);
    let v = d_.owner_value(IraOwner::Taxpayer).unwrap();
    // 12,000 at rhd + 8,000 at m1f (its account list, by registration).
    assert_eq!(v.total, d(20_000));
    assert_eq!(v.as_of, "2026-12-31");
    assert_eq!(v.reading, Reading::YearEnd);
    assert_eq!(v.captures.len(), 2);
    // One provider still before December 31 makes the whole provisional.
    let v = run(&[rhd("2027-01-04"), m1f("2026-11-30")], false, &[], &[])
        .owner_value(IraOwner::Taxpayer)
        .unwrap();
    assert_eq!(
        (v.reading, v.as_of.as_str()),
        (Reading::Provisional, "2026-11-30")
    );
}

#[test]
fn on_a_married_return_one_logins_iras_default_to_the_taxpayer_and_say_so() {
    let d_ = run(&[rhd("2026-10-20")], true, &[], &[]);
    assert_eq!(d_.owner_value(IraOwner::Taxpayer).unwrap().total, d(12_000));
    assert_eq!(d_.defaulted(), ["rhd"]);
    assert!(d_.blockers.is_empty());
}

#[test]
fn two_logins_with_unattributed_iras_on_a_married_return_are_refused() {
    let d_ = run(&[rhd("2026-10-20"), m1f("2026-10-21")], true, &[], &[]);
    for owner in IraOwner::BOTH {
        let why = refused(d_.owner_value(owner));
        assert!(why.contains("2 logins (m1f, rhd)"), "{why}");
    }
    assert!(d_.defaulted().is_empty());
    // The same captures on a single return are one person's.
    let one = run(&[rhd("2026-10-20"), m1f("2026-10-21")], false, &[], &[]);
    assert_eq!(
        one.owner_value(IraOwner::Taxpayer).unwrap().total,
        d(20_000)
    );
}

#[test]
fn designations_and_entity_owners_attribute_each_ira() {
    let snaps = [rhd("2026-10-20"), m1f("2026-10-21")];
    // The spouse's m1f IRA designated by its account id; rhd's is then the
    // one undesignated login's, the taxpayer's by default.
    let d_ = run(
        &snaps,
        true,
        &[designate("m1f", "acct-1111", IraOwner::Spouse)],
        &[],
    );
    assert_eq!(d_.owner_value(IraOwner::Taxpayer).unwrap().total, d(12_000));
    assert_eq!(d_.owner_value(IraOwner::Spouse).unwrap().total, d(8_000));
    assert_eq!(
        d_.designations[0].result,
        Ok(("2026-10-21".into(), Some(d(8_000))))
    );
    // The entity owners say the same with no designation at all.
    let entities = [
        entity("rhd", Some(Owner::Taxpayer), "active"),
        entity("m1f", Some(Owner::Spouse), "active"),
    ];
    let d_ = run(&snaps, true, &[], &entities);
    assert_eq!(d_.owner_value(IraOwner::Spouse).unwrap().total, d(8_000));
    assert_eq!(
        d_.components[0].accounts[0].placement,
        Placement::Ira {
            owner: IraOwner::Spouse,
            by: Attribution::EntityOwner
        }
    );
    // A joint entity says nothing about one person's IRA.
    let d_ = run(
        &[rhd("2026-10-20")],
        true,
        &[],
        &[entity("rhd", Some(Owner::Joint), "active")],
    );
    let why = refused(d_.owner_value(IraOwner::Taxpayer));
    assert!(why.contains("entity is joint"), "{why}");
}

#[test]
fn a_designation_is_refused_on_a_roth_or_taxable_account() {
    let d_ = run(
        &[rhd("2026-10-20")],
        false,
        &[designate("rhd", "SAMPLE3333", IraOwner::Taxpayer)],
        &[],
    );
    let why = d_.designations[0].result.clone().unwrap_err();
    assert!(
        why.contains("is a Roth IRA by its type (`ira_roth`)"),
        "{why}"
    );
    // Refused, never counted: the Roth stays out and the sum is refused.
    assert!(refused(d_.owner_value(IraOwner::Taxpayer)).contains("did not resolve"));
    let d_ = run(
        &[rhd("2026-10-20")],
        false,
        &[designate("rhd", "individual", IraOwner::Taxpayer)],
        &[],
    );
    assert!(d_.designations[0]
        .result
        .clone()
        .unwrap_err()
        .contains("not an IRA by its type"));
}

#[test]
fn an_unknown_or_untyped_account_is_not_an_ira_until_designated() {
    // rhd's coarse `cash` designation can be an IRA or not: named, not read.
    let mut snap = rhd("2026-10-20");
    snap["sources"]["net-worth/v1"]["accounts"][1]["type"] = json!("cash");
    let d_ = run(std::slice::from_ref(&snap), false, &[], &[]);
    assert_eq!(
        d_.components[0].accounts[1].placement,
        Placement::UnknownType
    );
    assert!(not_derived(d_.owner_value(IraOwner::Taxpayer)));
    // Designated, it counts.
    let d_ = run(
        &[snap],
        false,
        &[designate("rhd", "SAMPLE2222", IraOwner::Taxpayer)],
        &[],
    );
    assert_eq!(d_.owner_value(IraOwner::Taxpayer).unwrap().total, d(12_000));
    // A provider whose feed types no IRA (schw: cash or margin only).
    let schw = json!({
        "schema": positions::POSITION_SCHEMA, "provider": "schw", "as_of": "2026-10-20",
        "kind": "asset", "sources": { "brokerage-account-list/v1": { "items": [
            { "account_number": "…0001", "type": "CASH",
              "equity": { "amount": "4000.00", "currency": "USD" } } ] } },
    });
    let d_ = run(std::slice::from_ref(&schw), false, &[], &[]);
    assert_eq!(d_.components[0].accounts[0].placement, Placement::Untyped);
    let d_ = run(
        &[schw],
        false,
        &[designate("schw", "…0001", IraOwner::Taxpayer)],
        &[],
    );
    assert_eq!(d_.owner_value(IraOwner::Taxpayer).unwrap().total, d(4_000));
}

#[test]
fn a_closed_providers_reading_counts_only_after_december_31() {
    let closed = [entity("rhd", Some(Owner::Taxpayer), "closed")];
    let d_ = run(&[rhd("2026-10-20")], false, &[], &closed);
    assert!(d_.components.is_empty());
    assert_eq!(d_.excluded[0].0, "rhd");
    let d_ = run(&[rhd("2027-01-04")], false, &[], &closed);
    assert_eq!(d_.owner_value(IraOwner::Taxpayer).unwrap().total, d(12_000));
}

/// An m1-cli 0.1 capture taken before `tax pull` captured the account
/// list: product-line net worth, and positions stamped with each account's
/// id, name and registration but no `account_type`.
pub(crate) fn m1f_positions_only(as_of: &str) -> Value {
    fixture(
        include_str!("../../tests/fixtures/positions/m1f-ira-snapshot-positions-only.json"),
        as_of,
    )
}

/// m1-cli 0.2.0's net worth split by account, with no account list.
pub(crate) fn m1f_by_account(as_of: &str) -> Value {
    fixture(
        include_str!("../../tests/fixtures/positions/m1f-ira-snapshot-by-account.json"),
        as_of,
    )
}

#[test]
fn an_m1f_capture_without_its_account_list_reads_each_account_from_its_positions() {
    let d_ = run(&[m1f_positions_only("2026-10-13")], false, &[], &[]);
    let c = &d_.components[0];
    assert_eq!(c.feed, AccountFeed::Positions);
    let placed: Vec<(&str, &str, Option<Amount>)> = c
        .accounts
        .iter()
        .map(|a| (a.display(), a.placement.as_str(), a.total))
        .collect();
    assert_eq!(
        placed,
        [
            // The two holdings of the traditional (rollover) IRA, summed.
            ("Rollover (sample)", "traditional IRA", Some(d(7_900))),
            ("Roth (sample)", "Roth IRA (not in line 6)", Some(d(2_000))),
            ("Taxable (sample)", "not an IRA", Some(d(8_000))),
        ]
    );
    assert!(d_.blockers.is_empty() && d_.unread.is_empty());
    assert!(d_.unknown_types().is_empty());
    let v = d_.owner_value(IraOwner::Taxpayer).unwrap();
    assert_eq!((v.total, v.as_of.as_str()), (d(7_900), "2026-10-13"));
}

#[test]
fn an_old_m1f_capture_is_designated_by_account_name() {
    // The owner's word, by the account's name as its rows carry it — any
    // case — on the capture with no account list.
    for name in ["Rollover (sample)", "rollover (sample)"] {
        let d_ = run(
            &[m1f_positions_only("2026-10-13")],
            true,
            &[designate("m1f", name, IraOwner::Taxpayer)],
            &[],
        );
        assert_eq!(
            d_.designations[0].result,
            Ok(("2026-10-13".into(), Some(d(7_900)))),
            "{name}"
        );
        let v = d_.owner_value(IraOwner::Taxpayer).unwrap();
        assert_eq!(v.total, d(7_900));
        assert_eq!(
            d_.components[0].accounts[0].placement,
            Placement::Ira {
                owner: IraOwner::Taxpayer,
                by: Attribution::Designation
            }
        );
    }
    // Rows that carry neither `account_type` nor `registration` still name
    // their account: unknown type, so not read as an IRA and listed as one
    // that could be — until the designation counts it.
    let mut bare = m1f_positions_only("2026-10-13");
    for row in bare["sources"]["position-list/v1"]["items"]
        .as_array_mut()
        .unwrap()
    {
        row.as_object_mut().unwrap().remove("registration");
    }
    let d_ = run(std::slice::from_ref(&bare), false, &[], &[]);
    assert!(not_derived(d_.owner_value(IraOwner::Taxpayer)));
    let unknown: Vec<&str> = d_
        .unknown_types()
        .iter()
        .map(|(_, a)| a.display())
        .collect();
    assert_eq!(
        unknown,
        ["Rollover (sample)", "Roth (sample)", "Taxable (sample)"]
    );
    let d_ = run(
        &[bare],
        false,
        &[designate("m1f", "Rollover (sample)", IraOwner::Taxpayer)],
        &[],
    );
    assert_eq!(d_.owner_value(IraOwner::Taxpayer).unwrap().total, d(7_900));
    assert_eq!(d_.unknown_types().len(), 2, "the other two stay listed");
}

/// The positions-only capture with `edit` applied to its position rows.
fn positions_edited(edit: impl Fn(usize, &mut serde_json::Map<String, Value>)) -> Value {
    let mut snap = m1f_positions_only("2026-10-13");
    for (i, row) in snap["sources"]["position-list/v1"]["items"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        edit(i, row.as_object_mut().unwrap());
    }
    snap
}

#[test]
fn an_unnamed_position_stamped_a_traditional_ira_refuses_both_figures() {
    // The rollover's second holding names no account but is stamped
    // TRADITIONAL_IRA: an IRA is held that no feed of the capture can
    // value, so both figures are refused (the base's no-account-list rule).
    let one = positions_edited(|i, row| {
        if i == 1 {
            row.remove("account_id");
            row.remove("account_name");
        }
    });
    let d_ = run(&[one], true, &[], &[]);
    assert_eq!(d_.components[0].feed, AccountFeed::ProductLines);
    assert_eq!(d_.blockers.len(), 1, "{:?}", d_.blockers);
    let why = &d_.blockers[0];
    assert!(
        why.contains("`m1f`'s capture (2026-10-13): its positions are not read as accounts: 1 of its 4 positions name no account"),
        "{why}"
    );
    assert!(why.contains("hold a traditional IRA"), "{why}");
    assert!(
        d_.unread.is_empty(),
        "a blocker, not a note: {:?}",
        d_.unread
    );
    for owner in IraOwner::BOTH {
        assert!(refused(d_.owner_value(owner)).contains("hold a traditional IRA"));
    }
    // None names one: never merged into one account, and refused alike.
    let none = positions_edited(|_, row| {
        row.remove("account_id");
        row.remove("account_name");
    });
    let d_ = run(&[none], false, &[], &[]);
    assert!(d_.blockers[0].contains("4 of its 4 positions name no account"));
    let read: Vec<Option<&str>> = d_.components[0]
        .accounts
        .iter()
        .map(|a| a.account_type.as_deref())
        .collect();
    assert_eq!(read, [Some("Invest"), Some("Earn")]);
}

#[test]
fn an_unnamed_position_with_no_traditional_ira_is_named_not_refused() {
    // Without the rollover's two holdings no row is a traditional IRA: the
    // passed-over feed is a note, and the product lines' Invest total is
    // listed as of unknown type.
    let mut snap = positions_edited(|i, row| {
        if i == 2 {
            row.remove("account_id");
            row.remove("account_name");
        }
    });
    snap["sources"]["position-list/v1"]["items"]
        .as_array_mut()
        .unwrap()
        .drain(0..2);
    let d_ = run(&[snap], false, &[], &[]);
    assert_eq!(d_.components[0].feed, AccountFeed::ProductLines);
    assert!(d_.blockers.is_empty(), "{:?}", d_.blockers);
    let note = &d_.unread[0].1;
    assert!(
        note.contains("1 of its 2 positions name no account"),
        "{note}"
    );
    let unknown: Vec<(&str, Option<Amount>)> = d_
        .unknown_types()
        .iter()
        .map(|(_, a)| (a.display(), a.total))
        .collect();
    assert_eq!(unknown, [("Invest", Some(d(18_000)))]);
    assert!(not_derived(d_.owner_value(IraOwner::Taxpayer)));
}

#[test]
fn an_accounts_positions_that_disagree_on_its_type_read_as_unknown() {
    // The rollover's second holding says the account is taxable: neither
    // reading is trusted, the account is listed as of unknown type, and a
    // designation settles it.
    let snap = positions_edited(|i, row| {
        if i == 1 {
            row.insert("registration".into(), json!("INDIVIDUAL"));
        }
    });
    let d_ = run(std::slice::from_ref(&snap), false, &[], &[]);
    let rollover = &d_.components[0].accounts[0];
    assert_eq!(rollover.display(), "Rollover (sample)");
    assert_eq!(rollover.placement, Placement::UnknownType);
    assert_eq!(rollover.account_type, None);
    let note = &d_.unread[0].1;
    assert!(
        note.contains(
            "account `Rollover (sample)`'s positions disagree on its type (`TRADITIONAL_IRA`, \
             `INDIVIDUAL`)"
        ),
        "{note}"
    );
    assert_eq!(d_.unknown_types().len(), 1);
    let d_ = run(
        &[snap],
        false,
        &[designate("m1f", "Rollover (sample)", IraOwner::Taxpayer)],
        &[],
    );
    assert_eq!(d_.owner_value(IraOwner::Taxpayer).unwrap().total, d(7_900));
}

#[test]
fn a_holding_with_no_market_value_leaves_its_account_unvalued() {
    let snap = positions_edited(|i, row| {
        if i == 1 {
            row.remove("market_value");
        }
    });
    let d_ = run(&[snap], false, &[], &[]);
    assert_eq!(d_.components[0].accounts[0].total, None);
    // The other accounts keep their sums.
    assert_eq!(d_.components[0].accounts[1].total, Some(d(2_000)));
    let why = refused(d_.owner_value(IraOwner::Taxpayer));
    assert!(
        why.contains("`m1f` IRA `Rollover (sample)` has no readable balance"),
        "{why}"
    );
}

#[test]
fn a_name_two_accounts_share_is_refused_until_one_is_named_by_id() {
    let mut snap = m1f_positions_only("2026-10-13");
    snap["sources"]["position-list/v1"]["items"][2]["account_name"] = json!("Rollover (sample)");
    let d_ = run(
        std::slice::from_ref(&snap),
        false,
        &[designate("m1f", "Rollover (sample)", IraOwner::Taxpayer)],
        &[],
    );
    let why = d_.designations[0].result.clone().unwrap_err();
    assert!(
        why.contains("2 `m1f` accounts answer to `Rollover (sample)`"),
        "{why}"
    );
    let d_ = run(
        &[snap],
        false,
        &[designate("m1f", "acct-1111", IraOwner::Taxpayer)],
        &[],
    );
    assert_eq!(d_.owner_value(IraOwner::Taxpayer).unwrap().total, d(7_900));
}

#[test]
fn m1fs_net_worth_by_account_types_each_account_and_names_the_remainder() {
    let d_ = run(&[m1f_by_account("2026-10-28")], false, &[], &[]);
    let c = &d_.components[0];
    assert_eq!(c.feed, AccountFeed::NetWorthAccounts);
    let v = d_.owner_value(IraOwner::Taxpayer).unwrap();
    // The account's own total, cash included (the positions say 7,900).
    assert_eq!(v.total, d(8_000));
    // The Invest remainder no account matched is of unknown type: listed,
    // with its balance; Earn (savings) holds no IRA.
    let unknown: Vec<(&str, Option<Amount>)> = d_
        .unknown_types()
        .iter()
        .map(|(_, a)| (a.display(), a.total))
        .collect();
    assert_eq!(unknown, [("Invest", Some(d(50)))]);
    // Designation by the account's name works here too.
    let d_ = run(
        &[m1f_by_account("2026-10-28")],
        true,
        &[designate("m1f", "Rollover (sample)", IraOwner::Spouse)],
        &[],
    );
    assert_eq!(d_.owner_value(IraOwner::Spouse).unwrap().total, d(8_000));
}

#[test]
fn the_account_list_wins_over_the_other_feeds() {
    // The fixture with an account list also carries positions and product
    // lines: the list is read, each account valued by its own total.
    let d_ = run(&[m1f("2026-10-21")], false, &[], &[]);
    assert_eq!(d_.components[0].feed, AccountFeed::AccountList);
    assert_eq!(d_.owner_value(IraOwner::Taxpayer).unwrap().total, d(8_000));
    assert_eq!(d_.components[0].accounts[0].display(), "Sample Traditional");
}

#[test]
fn a_lumped_m1f_net_worth_alone_lists_its_invest_line_as_unknown() {
    // No account list and no positions: the product lines are all there
    // is. Earn holds no IRA; Invest could hold one, and is listed.
    let mut snap = m1f_positions_only("2026-10-13");
    snap["sources"]
        .as_object_mut()
        .unwrap()
        .remove("position-list/v1");
    let d_ = run(&[snap], false, &[], &[]);
    assert_eq!(d_.components[0].feed, AccountFeed::ProductLines);
    let unknown: Vec<(&str, Option<Amount>)> = d_
        .unknown_types()
        .iter()
        .map(|(_, a)| (a.display(), a.total))
        .collect();
    assert_eq!(unknown, [("Invest", Some(d(18_000)))]);
    assert!(not_derived(d_.owner_value(IraOwner::Taxpayer)));
}

#[test]
fn a_capture_listing_no_account_at_all_is_named_not_refused() {
    let snap = json!({
        "schema": positions::POSITION_SCHEMA, "provider": "m1f", "as_of": "2026-10-13",
        "kind": "asset", "sources": {},
    });
    let d_ = run(&[snap], false, &[], &[]);
    assert!(d_.blockers.is_empty());
    assert_eq!(d_.unread[0].0, "m1f");
    assert!(
        d_.unread[0].1.contains("lists no account"),
        "{}",
        d_.unread[0].1
    );
}

#[test]
fn the_m1f_rule_reads_both_spellings_and_the_product_lines() {
    for t in ["TRADITIONAL_IRA", "ira_traditional", "SEP_IRA", "ira_sep"] {
        assert_eq!(m1f_ira(t), Some(IraClass::Traditional), "{t}");
    }
    for t in ["ROTH_IRA", "ira_roth"] {
        assert_eq!(m1f_ira(t), Some(IraClass::Roth), "{t}");
    }
    for t in [
        "INDIVIDUAL",
        "individual",
        "JOINT",
        "joint",
        "Earn",
        "Spend",
        "Borrow",
    ] {
        assert_eq!(m1f_ira(t), Some(IraClass::NotIra), "{t}");
    }
    for t in ["Invest", "OTHER", "other", "SOMETHING_NEW"] {
        assert_eq!(m1f_ira(t), None, "{t}");
    }
}

#[test]
fn an_account_of_unknown_type_holding_nothing_is_not_listed() {
    let mut snap = rhd("2026-10-20");
    snap["sources"]["net-worth/v1"]["accounts"][1]["type"] = json!("cash");
    snap["sources"]["net-worth/v1"]["accounts"][1]["total"]["amount"] = json!("0.00");
    let d_ = run(&[snap], false, &[], &[]);
    assert_eq!(
        d_.components[0].accounts[1].placement,
        Placement::UnknownType
    );
    assert!(d_.unknown_types().is_empty());
}

#[test]
fn an_ira_with_no_readable_balance_refuses_its_owners_figure_only() {
    // The rhd traditional IRA (the spouse's, by designation) has no balance;
    // the m1f one (the taxpayer's) does.
    let mut snap = rhd("2026-10-20");
    snap["sources"]["net-worth/v1"]["accounts"][1]
        .as_object_mut()
        .unwrap()
        .remove("total");
    let d_ = run(
        &[snap, m1f("2026-10-21")],
        true,
        &[
            designate("rhd", "SAMPLE2222", IraOwner::Spouse),
            designate("m1f", "acct-1111", IraOwner::Taxpayer),
        ],
        &[],
    );
    let why = refused(d_.owner_value(IraOwner::Spouse));
    assert!(
        why.contains("`rhd` IRA `SAMPLE2222` has no readable balance in its capture (2026-10-20)"),
        "{why}"
    );
    // Not a blocker: the taxpayer's figure is whole.
    assert!(d_.blockers.is_empty());
    assert_eq!(d_.owner_value(IraOwner::Taxpayer).unwrap().total, d(8_000));
}

/// The rhd capture read, beside one unreadable capture of `provider`.
fn with_unreadable(provider: &str, designations: &[IraAccountDesignation]) -> Derivation {
    unreadable_as(provider, designations, positions::LeftOutWhy::Unparsed)
}

fn unreadable_as(
    provider: &str,
    designations: &[IraAccountDesignation],
    why: positions::LeftOutWhy,
) -> Derivation {
    derive(&Inputs {
        year: 2026,
        snapshots: &[rhd("2026-10-20")],
        entities: &[],
        today: TODAY,
        married: false,
        designations,
        unreadable: &[positions::LeftOut {
            provider: provider.into(),
            as_of: "2026-10-21".into(),
            why,
        }],
        passed_over: &[],
    })
}

#[test]
fn an_unreadable_capture_of_a_provider_that_types_iras_refuses_both_figures() {
    let d_ = with_unreadable("m1f", &[]);
    let why = refused(d_.owner_value(IraOwner::Taxpayer));
    assert!(
        why.contains("`m1f`: its capture of 2026-10-21 (`positions/2026-10-21/m1f.json`)"),
        "{why}"
    );
    assert!(refused(d_.owner_value(IraOwner::Spouse)).contains("m1f"));
    assert!(d_.unread.is_empty());
}

#[test]
fn an_unreadable_capture_of_a_provider_that_types_no_ira_is_only_named() {
    // schw's feeds type no account as an IRA: its file cannot change the sum.
    let d_ = with_unreadable("schw", &[]);
    assert!(d_.blockers.is_empty());
    assert_eq!(d_.owner_value(IraOwner::Taxpayer).unwrap().total, d(12_000));
    assert_eq!(d_.unread.len(), 1);
    assert_eq!(d_.unread[0].0, "schw");
    assert!(
        d_.unread[0]
            .1
            .contains("its feeds type no IRA and no designation names it"),
        "{}",
        d_.unread[0].1
    );
    // Designated, a schw account is an IRA the sum would miss: refused.
    let d_ = with_unreadable("schw", &[designate("schw", "…0001", IraOwner::Taxpayer)]);
    let why = refused(d_.owner_value(IraOwner::Taxpayer));
    assert!(why.contains("`schw`: its capture of 2026-10-21"), "{why}");
}

#[test]
fn a_refusal_and_an_absence_read_as_the_fill_names_them() {
    let refusal = OwnerValueError::Refused(vec!["a".into(), "b".into()]);
    assert_eq!(refusal.landing(), "refused");
    assert_eq!(
        refusal.to_string(),
        "refused: a; b — the sum would be incomplete"
    );
    let none = OwnerValueError::NotDerived("c".into());
    assert_eq!(
        (none.landing(), none.to_string()),
        ("not-derived", "not derived: c".into())
    );
}

#[test]
fn the_provider_vocabularies_classify_their_known_types() {
    assert_eq!(rhd_ira("ira_traditional"), Some(IraClass::Traditional));
    assert_eq!(rhd_ira("ira_roth"), Some(IraClass::Roth));
    assert_eq!(rhd_ira("joint_tenancy_with_ros"), Some(IraClass::NotIra));
    assert_eq!(rhd_ira("Individual"), Some(IraClass::NotIra));
    assert_eq!(rhd_ira("margin"), None);
    assert_eq!(m1f_ira("SEP_IRA"), Some(IraClass::Traditional));
    assert_eq!(m1f_ira("ROTH_IRA"), Some(IraClass::Roth));
    assert_eq!(m1f_ira("OTHER"), None);
    assert_eq!(wfr_ira("JOINT_CASH"), Some(IraClass::NotIra));
    // No capture has shown wfr's IRA spelling: not known, so not read.
    assert_eq!(wfr_ira("TRADITIONAL_IRA"), None);
}

/// Two open m1f accounts M1 cannot price, a traditional IRA (`Sample Old
/// Rollover`) and a joint account, beside a priced 8,000 traditional IRA:
/// all three feeds captured, and a 0.01 Invest remainder.
pub(crate) fn m1f_unpriced(as_of: &str) -> Value {
    fixture(
        include_str!("../../tests/fixtures/positions/m1f-ira-snapshot-unpriced.json"),
        as_of,
    )
}

/// The unpriced capture with its Invest remainder at `amount`, or without
/// the row (`None`).
pub(crate) fn m1f_unpriced_remainder(amount: Option<&str>) -> Value {
    let mut snap = m1f_unpriced("2026-10-30");
    let rows = snap["sources"]["net-worth/v1"]["accounts"]
        .as_array_mut()
        .unwrap();
    let i = rows
        .iter()
        .position(|r| r["type"] == "Invest" && r.get("account_id").is_none())
        .unwrap();
    match amount {
        Some(a) => rows[i]["total"]["amount"] = json!(a),
        None => {
            rows.remove(i);
        }
    }
    snap
}

/// The account-list item with this id, to edit.
pub(crate) fn list_item<'a>(
    snap: &'a mut Value,
    id: &str,
) -> &'a mut serde_json::Map<String, Value> {
    snap["sources"]["account-list/v1"]["items"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|i| i["id"] == id)
        .unwrap()
        .as_object_mut()
        .unwrap()
}

fn cents(c: i64) -> Amount {
    Amount::from_cents(c)
}

#[test]
fn an_unpriced_m1f_ira_under_a_one_cent_remainder_counts_as_zero_and_is_named() {
    let d_ = run(&[m1f_unpriced("2026-10-30")], false, &[], &[]);
    let c = &d_.components[0];
    assert_eq!(c.feed, AccountFeed::AccountList);
    let read: Vec<(&str, Option<Amount>, Option<Amount>)> = c
        .accounts
        .iter()
        .map(|a| (a.display(), a.total, a.unpriced_bound))
        .collect();
    assert_eq!(
        read,
        [
            ("Rollover (sample)", Some(d(8_000)), None),
            ("Sample Old Rollover", None, Some(cents(1))),
            ("Taxable (sample)", Some(d(8_000)), None),
            ("Sample Joint", None, Some(cents(1))),
        ]
    );
    // The priced IRA's 8,000 and the unpriced one at zero.
    let v = d_.owner_value(IraOwner::Taxpayer).unwrap();
    assert_eq!(v.total, d(8_000));
    assert!(d_.blockers.is_empty());
    // Named, with the remainder: the IRA only, not the joint account.
    let zeroed = d_.unpriced_zeroed();
    assert_eq!(zeroed.len(), 1);
    let (component, accounts, remainder) = &zeroed[0];
    assert_eq!(component.provider, "m1f");
    let names: Vec<&str> = accounts.iter().map(|a| a.display()).collect();
    assert_eq!(names, ["Sample Old Rollover"]);
    assert_eq!(*remainder, cents(1));
    // The unpriced IRA alone: the figure is 0.00, filled rather than refused.
    let mut alone = m1f_unpriced("2026-10-30");
    list_item(&mut alone, "acct-1111").insert("registration".into(), json!("ROTH_IRA"));
    let v = run(&[alone], false, &[], &[])
        .owner_value(IraOwner::Taxpayer)
        .unwrap();
    assert_eq!((v.total, v.as_of.as_str()), (Amount::ZERO, "2026-10-30"));
}

#[test]
fn a_remainder_over_the_tolerance_still_refuses() {
    let d_ = run(&[m1f_unpriced_remainder(Some("50.00"))], false, &[], &[]);
    assert_eq!(d_.components[0].accounts[1].unpriced_bound, None);
    assert!(d_.unpriced_zeroed().is_empty());
    let why = refused(d_.owner_value(IraOwner::Taxpayer));
    assert_eq!(
        why,
        "`m1f` IRA `Sample Old Rollover` has no readable balance in its capture (2026-10-30)"
    );
}

#[test]
fn no_remainder_row_still_refuses() {
    let d_ = run(&[m1f_unpriced_remainder(None)], false, &[], &[]);
    let why = refused(d_.owner_value(IraOwner::Taxpayer));
    assert!(
        why.contains("`Sample Old Rollover` has no readable balance"),
        "{why}"
    );
    // A lumped net worth has no remainder of its own: its Invest line is
    // every account's, so it bounds none of them.
    let mut lumped = m1f_unpriced("2026-10-30");
    lumped["sources"]["net-worth/v1"]["accounts"] = json!([
        { "type": "Invest", "total": { "amount": "0.01", "currency": "USD" } },
        { "type": "Earn", "total": { "amount": "1000.00", "currency": "USD" } },
    ]);
    let why = refused(run(&[lumped], false, &[], &[]).owner_value(IraOwner::Taxpayer));
    assert!(
        why.contains("`Sample Old Rollover` has no readable balance"),
        "{why}"
    );
}

#[test]
fn the_tolerance_is_one_dollar_either_side_of_zero() {
    for (remainder, counted) in [
        ("1.00", true),
        ("1.01", false),
        ("-0.25", true),
        ("-1.00", true),
        ("-1.01", false),
    ] {
        let d_ = run(&[m1f_unpriced_remainder(Some(remainder))], false, &[], &[]);
        assert_eq!(
            d_.owner_value(IraOwner::Taxpayer).is_ok(),
            counted,
            "{remainder}"
        );
    }
    assert_eq!(positions::UNPRICED_TOLERANCE, d(1));
}

#[test]
fn two_unpriced_iras_under_a_small_remainder_both_count_zero() {
    let mut snap = m1f_unpriced("2026-10-30");
    let joint = list_item(&mut snap, "acct-5555");
    joint.insert("registration".into(), json!("TRADITIONAL_IRA"));
    joint.insert("account_type".into(), json!("ira_traditional"));
    let d_ = run(&[snap], false, &[], &[]);
    assert_eq!(d_.owner_value(IraOwner::Taxpayer).unwrap().total, d(8_000));
    let zeroed = d_.unpriced_zeroed();
    let names: Vec<&str> = zeroed[0].1.iter().map(|a| a.display()).collect();
    assert_eq!(names, ["Sample Old Rollover", "Sample Joint"]);
}

#[test]
fn a_priced_ira_is_unaffected() {
    // Every IRA priced: a remainder of any size changes nothing.
    let mut snap = m1f_unpriced_remainder(Some("50.00"));
    list_item(&mut snap, "acct-4444").insert("registration".into(), json!("INDIVIDUAL"));
    let d_ = run(&[snap], false, &[], &[]);
    assert_eq!(d_.owner_value(IraOwner::Taxpayer).unwrap().total, d(8_000));
    assert!(d_.unpriced_zeroed().is_empty());
    // The remainder holds only what the net worth did not price: an IRA
    // the account list leaves unvalued but the net worth prices is not
    // proved empty by it.
    let mut snap = m1f_unpriced("2026-10-30");
    list_item(&mut snap, "acct-1111").remove("total_value");
    let d_ = run(&[snap], false, &[], &[]);
    assert_eq!(d_.components[0].accounts[0].unpriced_bound, None);
    let why = refused(d_.owner_value(IraOwner::Taxpayer));
    assert_eq!(
        why,
        "`m1f` IRA `Rollover (sample)` has no readable balance in its capture (2026-10-30)"
    );
}

#[test]
fn the_remainder_row_is_read_as_m1_cli_writes_it_from_any_feed() {
    // m1-cli names the row; it is found by its shape, named or not.
    let mut snap = m1f_unpriced("2026-10-30");
    snap["sources"]["net-worth/v1"]["accounts"][4]["name"] =
        json!("Invest (not matched to an account)");
    let d_ = run(std::slice::from_ref(&snap), false, &[], &[]);
    assert_eq!(d_.owner_value(IraOwner::Taxpayer).unwrap().total, d(8_000));
    // Without the account list the per-account net-worth rows are read,
    // and the same bound counts the unpriced IRA there.
    snap["sources"]
        .as_object_mut()
        .unwrap()
        .remove("account-list/v1");
    let d_ = run(&[snap], false, &[], &[]);
    assert_eq!(d_.components[0].feed, AccountFeed::NetWorthAccounts);
    assert_eq!(d_.owner_value(IraOwner::Taxpayer).unwrap().total, d(8_000));
    assert_eq!(
        d_.unpriced_zeroed()[0].1[0].display(),
        "Sample Old Rollover"
    );
}

#[test]
fn an_unpriced_account_of_unknown_type_proved_empty_is_not_listed() {
    // Designated, it would count $0.00: it cannot be an IRA missing money.
    let mut snap = m1f_unpriced("2026-10-30");
    let joint = list_item(&mut snap, "acct-5555");
    joint.insert("registration".into(), json!("OTHER"));
    joint.remove("account_type");
    let d_ = run(std::slice::from_ref(&snap), false, &[], &[]);
    assert_eq!(
        d_.components[0].accounts[3].placement,
        Placement::UnknownType
    );
    assert!(d_.unknown_types().is_empty());
    // Over the tolerance it may hold money, and is listed.
    snap["sources"]["net-worth/v1"]["accounts"][4]["total"]["amount"] = json!("50.00");
    let d_ = run(&[snap], false, &[], &[]);
    let unknown: Vec<&str> = d_
        .unknown_types()
        .iter()
        .map(|(_, a)| a.display())
        .collect();
    assert_eq!(unknown, ["Sample Joint"]);
}

/// A brokerage-profile capture from the CLI's own DTOs
/// (tests/fixtures/brokerage/): etrd's account list holds a 3,000
/// traditional IRA (`IRA`), an 800 Roth IRA and a taxable account; fid's a
/// 180 Roth IRA, a taxable account and one whose kind fid could not tell.
fn brokerage(provider: &str, positions: &str, accounts: &str) -> Value {
    positions::assemble(
        provider,
        "2026-10-20",
        PositionKind::Asset,
        &[
            ("position-list/v1", serde_json::from_str(positions).unwrap()),
            (
                "brokerage-account-list/v1",
                serde_json::from_str(accounts).unwrap(),
            ),
        ],
    )
}

#[test]
fn a_brokerage_account_list_types_each_account_by_its_registration() {
    let etrd = brokerage(
        "etrd",
        include_str!("../../tests/fixtures/brokerage/etrd-positions.json"),
        include_str!("../../tests/fixtures/brokerage/etrd-accounts.json"),
    );
    let fid = brokerage(
        "fid",
        include_str!("../../tests/fixtures/brokerage/fid-positions.json"),
        include_str!("../../tests/fixtures/brokerage/fid-accounts.json"),
    );
    let d_ = run(&[etrd, fid], false, &[], &[]);
    let placed = |i: usize| -> Vec<(&str, &str)> {
        d_.components[i]
            .accounts
            .iter()
            .map(|a| (a.account.as_deref().unwrap_or("?"), a.placement.as_str()))
            .collect()
    };
    assert_eq!(d_.components[0].provider, "etrd");
    assert_eq!(d_.components[0].feed, AccountFeed::AccountList);
    assert_eq!(
        placed(0),
        [
            ("…1111", "not an IRA"),
            ("…2222", "Roth IRA (not in line 6)"),
            ("…3333", "traditional IRA"),
        ]
    );
    assert_eq!(
        placed(1),
        [
            ("…1111", "not an IRA"),
            ("…2222", "Roth IRA (not in line 6)"),
            ("…4444", "unknown type (not read as an IRA)"),
        ]
    );
    // The one traditional IRA, at its equity (cash included).
    let v = d_.owner_value(IraOwner::Taxpayer).expect("derived");
    assert_eq!(v.total, d(3_000));
}

#[test]
fn the_brokerage_registrations_map_to_line_6() {
    for r in ["IRA", "IRA_ROLLOVER", "SEPIRA", "SIMPLE_IRA"] {
        assert_eq!(etrd_ira(r), Some(IraClass::Traditional), "{r}");
    }
    for r in ["ROTHIRA", "CONVERSION_ROTH_IRA"] {
        assert_eq!(etrd_ira(r), Some(IraClass::Roth), "{r}");
    }
    for r in ["INDIVIDUAL", "BENFIRA", "INDIVIDUAL_K", "CUSTODIAL"] {
        assert_eq!(etrd_ira(r), Some(IraClass::NotIra), "{r}");
    }
    assert_eq!(etrd_ira("SOMETHING_NEW"), None);
    // fid: both spellings, the registration and the family kind.
    for k in ["ROLLOVER_IRA", "ira_rollover", "IRA", "ira_traditional"] {
        assert_eq!(fid_ira(k), Some(IraClass::Traditional), "{k}");
    }
    assert_eq!(fid_ira("ROTH_IRA"), Some(IraClass::Roth));
    for k in ["HSA", "hsa", "INHERITED_IRA", "EMPLOYER_PLAN", "individual"] {
        assert_eq!(fid_ira(k), Some(IraClass::NotIra), "{k}");
    }
    assert_eq!(fid_ira("unknown"), None);
}

#[test]
fn a_capture_long_after_december_31_is_provisional_and_the_nearer_one_wins() {
    let dates = |ds: &[&str]| live(ds);
    assert_eq!(reading_of("2027-01-07", 2026), Reading::YearEnd);
    assert_eq!(reading_of("2027-01-08", 2026), Reading::Provisional);
    // December 30, then nothing until April: December 30 is nearer.
    let gap = dates(&["2026-12-30", "2027-04-15"]);
    assert_eq!(pick(&gap, 2026), Some(("2026-12-30", Reading::Provisional)));
    // October, then January 20: January 20 is nearer, still provisional.
    let late = dates(&["2026-10-01", "2027-01-20"]);
    assert_eq!(
        pick(&late, 2026),
        Some(("2027-01-20", Reading::Provisional))
    );
    // An April capture alone is provisional, so its value is named as such.
    let v = run(&[rhd("2027-04-15")], false, &[], &[])
        .owner_value(IraOwner::Taxpayer)
        .unwrap();
    assert_eq!(v.reading, Reading::Provisional);
}

#[test]
fn an_offline_feeds_own_date_dates_the_reading() {
    // Pulled on January 3, but the account list serves an October import.
    let mut accounts: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/brokerage/etrd-accounts.json"
    ))
    .unwrap();
    accounts["as_of"] = json!("2026-10-01");
    let snap = positions::assemble(
        "etrd",
        "2027-01-03",
        PositionKind::Asset,
        &[("brokerage-account-list/v1", accounts)],
    );
    let d_ = derive(&Inputs {
        year: 2026,
        snapshots: &[snap],
        entities: &[],
        today: "2027-01-03",
        married: false,
        designations: &[],
        unreadable: &[],
        passed_over: &[],
    });
    let c = &d_.components[0];
    assert_eq!(
        (c.as_of.as_str(), c.reading),
        ("2026-10-01", Reading::Provisional)
    );
    assert!(c.stale());
    let v = d_.owner_value(IraOwner::Taxpayer).unwrap();
    assert_eq!(
        (v.as_of.as_str(), v.reading),
        ("2026-10-01", Reading::Provisional)
    );
}

#[test]
fn a_by_type_capture_listing_no_account_is_named() {
    let mut snap = rhd("2026-10-20");
    snap["sources"]["net-worth/v1"]["accounts"] = json!([]);
    let d_ = run(&[snap], false, &[], &[]);
    assert_eq!(d_.unread.len(), 1, "{:?}", d_.unread);
    assert_eq!(d_.unread[0].0, "rhd");
    assert!(
        d_.unread[0].1.contains("lists no account"),
        "{}",
        d_.unread[0].1
    );
}

#[test]
fn a_page_capped_positions_feed_refuses_both_figures() {
    let mut snap = m1f_positions_only("2026-10-13");
    snap["sources"]["position-list/v1"]["truncated"] = json!(true);
    let d_ = run(&[snap], false, &[], &[]);
    assert_eq!(d_.components[0].feed, AccountFeed::ProductLines);
    assert!(refused(d_.owner_value(IraOwner::Taxpayer)).contains("page-capped"));
    assert!(refused(d_.owner_value(IraOwner::Spouse)).contains("page-capped"));
}

#[test]
fn a_warned_feed_is_carried_on_its_ira_component() {
    let mut snap = rhd("2026-10-20");
    snap["sources"]["net-worth/v1"]["warnings"] = json!([
        { "code": "short-read", "message": "one account could not be read" }
    ]);
    let d_ = run(&[snap], false, &[], &[]);
    let warned: Vec<_> = d_.warned().collect();
    assert_eq!(warned.len(), 1);
    assert_eq!(
        (warned[0].provider.as_str(), warned[0].feed.as_str()),
        ("rhd", "net-worth/v1")
    );
}

#[test]
fn an_offline_capture_is_picked_by_its_figures_date() {
    // Two pulls in the window; only the later holds the year-end import.
    let reimported = offline(&[("2027-01-02", "2026-10-01"), ("2027-01-05", "2026-12-31")]);
    assert_eq!(
        pick(&reimported, 2026),
        Some(("2027-01-05", Reading::YearEnd))
    );
    // The year-end import pulled after the window still wins.
    let late = offline(&[("2027-01-02", "2026-10-01"), ("2027-01-20", "2026-12-31")]);
    assert_eq!(pick(&late, 2026), Some(("2027-01-20", Reading::YearEnd)));
    // A year-end import pulled late beats a mid-December capture.
    let nearer = offline(&[("2026-12-15", "2026-12-15"), ("2027-03-01", "2026-12-31")]);
    assert_eq!(pick(&nearer, 2026), Some(("2027-03-01", Reading::YearEnd)));
    // The same import pulled twice: the later pull is read.
    let twice = offline(&[("2027-01-02", "2026-12-31"), ("2027-01-04", "2026-12-31")]);
    assert_eq!(pick(&twice, 2026), Some(("2027-01-04", Reading::YearEnd)));
    // With none in the window, the nearer figures' date wins.
    let stale = offline(&[("2027-01-03", "2026-10-01"), ("2026-12-20", "2026-12-20")]);
    assert_eq!(
        pick(&stale, 2026),
        Some(("2026-12-20", Reading::Provisional))
    );
}

/// A good file the reader cannot read is never to be removed: the blocker
/// says what its reason calls for.
#[test]
fn an_unreadable_capture_is_refused_with_its_own_remedy() {
    let newer = positions::LeftOutWhy::OtherVersion("tax-position/v2".into());
    let why = refused(unreadable_as("m1f", &[], newer).owner_value(IraOwner::Taxpayer));
    assert!(why.contains("is a tax-position/v2 snapshot"), "{why}");
    assert!(why.contains("keep the file"), "{why}");
    assert!(!why.contains("remove"), "{why}");
    // A torn year-end file is restored, or the value stated by hand: a pull
    // does not replace the capture the year's value reads.
    let torn = positions::LeftOut {
        provider: "m1f".into(),
        as_of: "2027-01-02".into(),
        why: positions::LeftOutWhy::Unparsed,
    };
    let why = refused(
        derive(&Inputs {
            year: 2026,
            snapshots: &[rhd("2026-10-20")],
            entities: &[],
            today: TODAY,
            married: false,
            designations: &[],
            unreadable: std::slice::from_ref(&torn),
            passed_over: &[],
        })
        .owner_value(IraOwner::Taxpayer),
    );
    assert!(
        why.contains("does not parse") && why.contains("restore the file"),
        "{why}"
    );
    assert!(why.contains("ira.<owner>.year_end_value") && !why.contains("remove"));
}

#[test]
fn a_capture_whose_figures_cannot_be_read_is_still_picked() {
    // The year-end capture is torn: it is chosen by its directory date, so
    // the figure is refused rather than read from December 20.
    let mut candidates = live(&["2026-12-20"]);
    candidates.push(Candidate::unread("2027-01-02"));
    assert_eq!(
        pick(&candidates, 2026),
        Some(("2027-01-02", Reading::YearEnd))
    );
}

#[test]
fn a_closed_providers_provisional_unreadable_capture_is_excluded() {
    let closed = [entity("m1f", Some(Owner::Taxpayer), "closed")];
    let run_closed = |designations: &[IraAccountDesignation]| {
        derive(&Inputs {
            year: 2026,
            snapshots: &[rhd("2026-10-20")],
            entities: &closed,
            today: TODAY,
            married: false,
            designations,
            unreadable: &[positions::LeftOut {
                provider: "m1f".into(),
                as_of: "2026-10-21".into(),
                why: positions::LeftOutWhy::Unparsed,
            }],
            passed_over: &[],
        })
    };
    let d_ = run_closed(&[]);
    assert!(d_.blockers.is_empty(), "{:?}", d_.blockers);
    assert_eq!(d_.excluded[0].0, "m1f");
    assert_eq!(d_.owner_value(IraOwner::Taxpayer).unwrap().total, d(12_000));
    // Its designation is refused as a closed provider's is.
    let d_ = run_closed(&[designate("m1f", "SAMPLE1", IraOwner::Taxpayer)]);
    let why = d_.designations[0].result.clone().unwrap_err();
    assert!(why.contains("entity is closed"), "{why}");
}

#[test]
fn a_lost_provisional_capture_gives_way_to_a_new_pull() {
    // 2026-10-21 is provisional: pulling again replaces it.
    let why = refused(with_unreadable("m1f", &[]).owner_value(IraOwner::Taxpayer));
    assert!(
        why.contains(
            "pull again: any capture that reads takes its place; otherwise state the \
                      December 31 value by hand"
        ),
        "{why}"
    );
    assert!(!why.contains("does not replace it"), "{why}");
    // Another login's capture also offers the hand figure.
    let other = positions::LeftOutWhy::OtherLogin("keep the file".into());
    let why = refused(unreadable_as("m1f", &[], other).owner_value(IraOwner::Taxpayer));
    assert!(
        why.contains("keep the file; or state the December 31 value by hand"),
        "{why}"
    );
}

/// A torn provisional capture never outranks one that reads: a later pull
/// after December 31, or one further from it, still takes its place. A torn
/// year-end capture is chosen over any provisional one, and the torn one
/// is chosen only when nothing reads.
#[test]
fn an_unreadable_provisional_capture_gives_way_to_any_that_reads() {
    // Torn after the window; a later live pull is farther from December 31.
    let mut c = live(&["2027-03-01"]);
    c.push(Candidate::unread("2027-02-01"));
    assert_eq!(pick(&c, 2026), Some(("2027-03-01", Reading::Provisional)));
    // Torn just before December 31; the new pull is farther away.
    let mut c = live(&["2027-04-01"]);
    c.push(Candidate::unread("2026-12-28"));
    assert_eq!(pick(&c, 2026), Some(("2027-04-01", Reading::Provisional)));
    // Nothing reads: the torn capture is chosen, so the figure is refused.
    let c = vec![Candidate::unread("2027-02-01")];
    assert_eq!(pick(&c, 2026), Some(("2027-02-01", Reading::Provisional)));
    // A torn year-end capture outranks a readable provisional one...
    let mut c = live(&["2026-12-20"]);
    c.push(Candidate::unread("2027-01-02"));
    assert_eq!(pick(&c, 2026), Some(("2027-01-02", Reading::YearEnd)));
    // ...but not a readable year-end one.
    let mut c = live(&["2027-01-05"]);
    c.push(Candidate::unread("2027-01-02"));
    assert_eq!(pick(&c, 2026), Some(("2027-01-05", Reading::YearEnd)));
}

/// A designation naming a provider whose chosen capture did not read points
/// at that capture and its remedy, not at a new pull.
#[test]
fn a_designation_on_an_unreadable_capture_names_it() {
    let other = positions::LeftOutWhy::OtherVersion("tax-position/v2".into());
    let d_ = unreadable_as(
        "m1f",
        &[designate("m1f", "SAMPLE1", IraOwner::Taxpayer)],
        other,
    );
    let why = d_.designations[0].result.clone().unwrap_err();
    assert!(why.contains("its capture of 2026-10-21"), "{why}");
    assert!(!why.contains("no captured position"), "{why}");
    assert!(!why.contains("tax pull --only positions"), "{why}");
}

/// A newer capture the reader cannot read (another version, say) is passed
/// over for an older readable one, and named with its remedy.
#[test]
fn a_newer_unreadable_capture_passed_over_is_named() {
    let mut c = live(&["2026-06-01"]);
    c.push(Candidate::unread("2026-11-01"));
    let (chosen, reading) = pick(&c, 2026).unwrap();
    assert_eq!((chosen, reading), ("2026-06-01", Reading::Provisional));
    let over: Vec<&str> = passed_over(&c, 2026, chosen)
        .iter()
        .map(|c| c.dir.as_str())
        .collect();
    assert_eq!(over, ["2026-11-01"]);
    // One further from December 31 than the choice is not named.
    let mut c = live(&["2026-11-01"]);
    c.push(Candidate::unread("2026-06-01"));
    assert!(passed_over(&c, 2026, "2026-11-01").is_empty());

    let d_ = derive(&Inputs {
        year: 2026,
        snapshots: &[rhd("2026-10-20")],
        entities: &[],
        today: TODAY,
        married: false,
        designations: &[],
        unreadable: &[],
        passed_over: &[positions::LeftOut {
            provider: "rhd".into(),
            as_of: "2026-11-01".into(),
            why: positions::LeftOutWhy::OtherVersion("tax-position/v2".into()),
        }],
    });
    let named = d_
        .unread
        .iter()
        .find(|(p, _)| p == "rhd")
        .map(|(_, why)| why.clone())
        .expect("named");
    assert!(named.contains("its capture of 2026-11-01"), "{named}");
    assert!(named.contains("update this reader"), "{named}");
    assert!(
        named.contains("reads another capture, farther from December 31"),
        "{named}"
    );
    assert!(!named.contains("older"), "{named}");

    // The chosen capture can be the newer one: a torn December 31 capture
    // passed over for a readable year-end one a few days later.
    let mut c = live(&["2027-01-04"]);
    c.push(Candidate::unread("2026-12-31"));
    assert_eq!(pick(&c, 2026), Some(("2027-01-04", Reading::YearEnd)));
    let over: Vec<&str> = passed_over(&c, 2026, "2027-01-04")
        .iter()
        .map(|c| c.dir.as_str())
        .collect();
    assert_eq!(over, ["2026-12-31"]);
    let d_ = derive(&Inputs {
        year: 2026,
        snapshots: &[rhd("2026-10-20")],
        entities: &[],
        today: TODAY,
        married: false,
        designations: &[],
        unreadable: &[],
        passed_over: &[positions::LeftOut {
            provider: "rhd".into(),
            as_of: "2026-12-31".into(),
            why: positions::LeftOutWhy::Unparsed,
        }],
    });
    let named = &d_.unread.iter().find(|(p, _)| p == "rhd").expect("named").1;
    assert!(named.contains("restore the file from a copy"), "{named}");
    assert!(!named.contains("next pull"), "{named}");

    // A closed provider's passed-over capture is not named: its older
    // reading is excluded, not read.
    let closed = [entity("rhd", Some(Owner::Taxpayer), "closed")];
    let d_ = derive(&Inputs {
        year: 2026,
        snapshots: &[rhd("2027-01-04")],
        entities: &closed,
        today: TODAY,
        married: false,
        designations: &[],
        unreadable: &[],
        passed_over: &[positions::LeftOut {
            provider: "rhd".into(),
            as_of: "2026-12-31".into(),
            why: positions::LeftOutWhy::Unparsed,
        }],
    });
    assert!(d_.unread.iter().all(|(p, _)| p != "rhd"), "{:?}", d_.unread);
}

/// sfi's accounts are its bank net worth; its Invest positions are no
/// account feed. A position stamped `is_retirement` is a retirement account
/// nothing here can type or value, so both figures are refused; Invest
/// positions in a taxable account change nothing.
#[test]
fn an_sfi_retirement_position_refuses_both_figures() {
    let snap = |retirement: bool| {
        let mut positions: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/brokerage/sfi-positions.json"
        ))
        .unwrap();
        if retirement {
            positions["items"][0]["is_retirement"] = json!(true);
            positions["items"][0]["registration"] = json!("SAMPLE_IRA");
        }
        json!({
            "schema": positions::POSITION_SCHEMA, "provider": "sfi", "as_of": "2026-10-20",
            "kind": "asset", "sources": {
                "net-worth/v1": { "schema": "net-worth/v1", "accounts": [
                    { "account_number": "SAMPLE3333", "name": "Checking", "type": "checking",
                      "total": { "amount": "1500.00", "currency": "USD" } } ] },
                "position-list/v1": positions
            },
        })
    };
    let d_ = run(&[snap(false)], false, &[], &[]);
    assert!(d_.blockers.is_empty(), "{:?}", d_.blockers);
    let d_ = run(&[snap(true)], false, &[], &[]);
    assert_eq!(d_.blockers.len(), 1, "{:?}", d_.blockers);
    assert!(
        d_.blockers[0].contains("1 of its positions are stamped as held in a retirement account"),
        "{:?}",
        d_.blockers
    );
    for owner in IraOwner::BOTH {
        assert!(refused(d_.owner_value(owner)).contains("retirement account"));
    }
}
