use super::*;
use crate::drive::Backend;

mod sfi;

fn store_at(dir: &std::path::Path) -> Store {
    Store::new(Backend::Mount(dir.to_path_buf()))
}

fn summary(principal: &str, accrued: &str, payoff: &str) -> Value {
    json!({
        "schema": "loan-summary/v1",
        "account": "****1234",
        "as_of": "2026-08-17",
        "loan_count": 4,
        "principal_balance": { "amount": principal, "currency": "USD" },
        "accrued_interest": { "amount": accrued, "currency": "USD" },
        "payoff_amount": { "amount": payoff, "currency": "USD" },
        "interest_rate": "5.375%",
        "repayment_plan": "SAVE",
        "next_payment_amount": { "amount": "0.00", "currency": "USD" },
        "next_payment_due_date": "2026-09-15"
    })
}

fn loan_list() -> Value {
    json!({
        "schema": "loan-list/v1",
        "items": [
            { "id": "01", "principal_balance": { "amount": "15500.00", "currency": "USD" },
              "accrued_interest": { "amount": "206.27", "currency": "USD" } }
        ]
    })
}

#[test]
fn every_per_symbol_source_declares_its_cost_keys() {
    for s in POSITION_SOURCES {
        let per_symbol = s.commands.iter().any(|c| c.schema == "position-list/v1");
        assert_eq!(
            s.cost.is_some(),
            per_symbol,
            "{}: cost keys are declared exactly for per-symbol feeds",
            s.source_cli
        );
    }
    // The average-price feeds that serve options say how they mark them.
    for cli in ["schw", "alp"] {
        let keys = source_for(cli).and_then(|s| s.cost).unwrap();
        assert!(
            matches!(keys.options, OptionMarker::Field { .. }),
            "{cli} marks its option rows"
        );
    }
}

#[test]
fn nelnet_is_registered_as_a_debt_source_with_both_commands() {
    let s = source_for("nlnt").expect("nlnt is in the registry");
    assert_eq!(s.kind, PositionKind::Debt);
    assert_eq!(s.commands.len(), 2);
    assert_eq!(s.commands[0].args, ["summary", "--json"]);
    assert_eq!(s.commands[0].schema, "loan-summary/v1");
    // `loans` is a subcommand group — the data command is `loans list`.
    assert_eq!(s.commands[1].args, ["loans", "list", "--json"]);
    assert_eq!(s.commands[1].schema, "loan-list/v1");
    // A provider with no position is simply not a source.
    assert!(source_for("some-other-cli").is_none());
}

/// A PennyMac `loan-summary/v1` — same schema, mortgage shape: principal +
/// rate + escrow, but none of a student loan's accrued/payoff figures.
fn mortgage_summary(principal: &str) -> Value {
    json!({
        "schema": "loan-summary/v1",
        "loan_number": "****5678",
        "amount_due": { "amount": "1800.00", "currency": "USD" },
        "principal_balance": { "amount": principal, "currency": "USD" },
        "escrow_balance": { "amount": "2400.00", "currency": "USD" },
        "interest_rate": "6.125%",
        "monthly_principal_interest": { "amount": "1500.00", "currency": "USD" },
        "maturity_date": "2054-01-01"
    })
}

#[test]
fn captured_loan_types_the_mortgage_summary_for_the_amortization_check() {
    use crate::estimate::amortization::Ymd;
    let mut summary = mortgage_summary("287500.00");
    let m = summary.as_object_mut().unwrap();
    m.insert("due_date".into(), json!("2026-09-01"));
    m.insert(
        "original_amount".into(),
        json!({"amount": "300000.00", "currency": "USD"}),
    );
    m.insert("term_months".into(), json!(360));
    m.insert(
        "ytd_interest_paid".into(),
        json!({"amount": "11000.00", "currency": "USD"}),
    );
    m.insert(
        "ytd_principal_paid".into(),
        json!({"amount": "2000.00", "currency": "USD"}),
    );
    m.insert("delinquent_payments".into(), json!(0));
    let snap = assemble(
        "pmac",
        "2026-08-18",
        PositionKind::Debt,
        &[("loan-summary/v1", summary)],
    );
    let c = captured_loan(&snap).unwrap();
    assert_eq!(c.provider, "pmac");
    assert_eq!(c.as_of, Ymd::parse("2026-08-18").ok());
    assert_eq!(c.principal_balance, Amount::parse("287500.00").ok());
    assert_eq!(c.rate, Rate::from_percent_str("6.125%").ok());
    assert_eq!(c.payment, Amount::parse("1500.00").ok());
    assert_eq!(c.next_due, Ymd::parse("2026-09-01").ok());
    assert_eq!(c.maturity, Ymd::parse("2054-01-01").ok());
    assert_eq!(c.term_months, Some(360));
    assert_eq!(c.ytd_interest_paid, Amount::parse("11000.00").ok());
    assert_eq!(c.ytd_principal_paid, Amount::parse("2000.00").ok());
    assert_eq!(c.delinquent_payments, Some(0));

    // An asset snapshot is not a loan.
    let asset = assemble("m1f", "2026-08-18", PositionKind::Asset, &[]);
    assert!(captured_loan(&asset).is_none());
}

#[test]
fn student_loans_read_the_loan_list_and_count_what_they_skip() {
    // The shared fixture's loan carries no rate, so it is skipped too.
    let mut list = loan_list();
    let items = list["items"].as_array_mut().unwrap();
    items.push(json!({ "id": "02", "interest_rate": "4.500%",
            "principal_balance": { "amount": "8000.00", "currency": "USD" } }));
    items.push(json!({ "id": "03", "interest_rate": "5.000%" }));
    let snap = assemble(
        "nlnt",
        "2026-08-18",
        PositionKind::Debt,
        &[("loan-list/v1", list)],
    );
    let (loans, skipped) = student_loans(&snap);
    assert_eq!(skipped, 2);
    assert_eq!(loans.len(), 1);
    assert_eq!(loans[0].balance, Amount::parse("8000.00").unwrap());
    assert_eq!(loans[0].rate, Rate::from_percent_str("4.5%").unwrap());
}

#[test]
fn loan_checks_route_student_books_and_mortgages() {
    let money = |a: &str| json!({ "amount": a, "currency": "USD" });
    let book = assemble(
        "nlnt",
        "2026-08-18",
        PositionKind::Debt,
        &[
            ("loan-summary/v1", summary("13650.00", "0.00", "13650.00")),
            (
                "loan-list/v1",
                json!({ "schema": "loan-list/v1", "items": [
                    { "id": "01", "interest_rate": "5.000%", "principal_balance": money("10000.00") },
                    { "id": "02", "interest_rate": "4.000%", "principal_balance": money("3650.00") },
                    { "id": "03", "principal_balance": money("50.00") },
                ]}),
            ),
        ],
    );
    let mortgage = assemble(
        "pmac",
        "2026-08-18",
        PositionKind::Debt,
        &[("loan-summary/v1", mortgage_summary("287500.00"))],
    );
    let mut undated = book.clone();
    undated["as_of"] = json!("someday");
    let asset = assemble("m1f", "2026-08-18", PositionKind::Asset, &[]);
    let (m, s) = loan_checks(&[book, mortgage, undated, asset], Amount::from_cents(500));
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].provider, "nlnt");
    assert_eq!(s[0].year(), 2026);
    assert_eq!((s[0].loans, s[0].skipped), (2, 1));
    assert_eq!(s[0].accrual, Amount::parse("646.05").unwrap());
    assert_eq!(m.len(), 1);
    assert_eq!(m[0].provider, "pmac");
    // The fixture summary carries no YTD figures: named, not guessed.
    assert!(m[0].missing.contains(&"ytd_interest_paid"));
}

#[test]
fn pennymac_is_registered_as_a_debt_source_and_surfaces_its_principal() {
    let s = source_for("pmac").expect("pmac is in the registry");
    assert_eq!(s.kind, PositionKind::Debt);
    assert_eq!(s.commands.len(), 1);
    assert_eq!(s.commands[0].args, ["summary", "--json"]);
    assert_eq!(s.commands[0].schema, "loan-summary/v1");

    // PennyMac's loan-summary/v1 carries principal_balance but not the
    // accrued/payoff a student loan has — key_figures surfaces what's present
    // and omits what isn't, rather than erroring or inventing zeros.
    let snap = assemble(
        "pmac",
        "2026-08-18",
        PositionKind::Debt,
        &[("loan-summary/v1", mortgage_summary("287500.00"))],
    );
    let figs = key_figures(&snap);
    assert_eq!(figs["principal_balance"]["amount"], "287500.00");
    assert!(figs.get("accrued_interest").is_none());
    assert!(figs.get("payoff_amount").is_none());

    // The read projection must surface the mortgage's OWN figures (escrow,
    // monthly P&I, amount due, maturity, rate) — not just the fields a
    // student loan happens to share — or the row lands on disk and vanishes
    // on the way out.
    let view = debt_view(snap.get("sources"));
    assert_eq!(view["principal_balance"]["amount"], "287500.00");
    assert_eq!(view["escrow_balance"]["amount"], "2400.00");
    assert_eq!(view["monthly_principal_interest"]["amount"], "1500.00");
    assert_eq!(view["amount_due"]["amount"], "1800.00");
    assert_eq!(view["maturity_date"], "2054-01-01");
    assert_eq!(view["interest_rate"], "6.125%");
    // A mortgage has no separately-accruing unpaid-interest balance to target.
    assert_eq!(view["paydown_candidate"], false);
}

/// An M1 `net-worth/v1` where gross `assets` (held) exceeds net `total` (net
/// worth) — the case that only makes sense once the provider carries internal
/// borrowing (M1 Borrow/margin), and the one that proves the held-vs-net basis
/// is kept distinct. Per-account balances sum to the gross held figure.
fn net_worth(assets: &str, net: &str) -> Value {
    json!({
        "schema": "net-worth/v1",
        "total": { "amount": net, "currency": "USD" },
        "assets": { "amount": assets, "currency": "USD" },
        "asset_ratio": "0.83",
        "accounts": [
            { "type": "Invest", "total": { "amount": "80000.00", "currency": "USD" } },
            { "type": "Earn", "total": { "amount": "40000.00", "currency": "USD" } }
        ]
    })
}

#[test]
fn m1_is_registered_as_an_asset_source_and_surfaces_held_balance_vs_net_worth() {
    let s = source_for("m1f").expect("m1f is in the registry");
    assert_eq!(s.kind, PositionKind::Asset);
    assert_eq!(s.commands.len(), 3);
    assert_eq!(s.commands[0].args, ["net-worth", "--json"]);
    assert_eq!(s.commands[0].schema, "net-worth/v1");
    assert_eq!(s.commands[1].args, ["positions", "list", "--json"]);
    assert_eq!(s.commands[1].schema, "position-list/v1");
    // The account list values each account (its IRAs among them); an
    // m1f without it keeps the core feeds.
    assert_eq!(s.commands[2].args, ["accounts", "list", "--json"]);
    assert_eq!(s.commands[2].schema, crate::accounts::ACCOUNT_LIST_SCHEMA);
    assert!(!s.commands[2].required);

    let snap = assemble(
        "m1f",
        "2026-08-19",
        PositionKind::Asset,
        &[("net-worth/v1", net_worth("120000.00", "100000.00"))],
    );
    // The read keeps the held balance (`assets`) and net worth separate, so
    // the asset column and the debt column stay on the same (gross) basis.
    let view = asset_view(snap.get("sources"));
    assert_eq!(view["assets"]["amount"], "120000.00");
    assert_eq!(view["net_worth"]["amount"], "100000.00");
    assert_eq!(view["accounts"][0]["type"], "Invest");
    // The pull-row headline is the held balance, not net worth or a debt triple.
    let figs = key_figures(&snap);
    assert_eq!(figs["assets"]["amount"], "120000.00");
    assert!(figs.get("net_worth").is_none());
    assert!(figs.get("principal_balance").is_none());

    // provider_view dispatches on kind: an asset row carries both figures.
    let row = provider_view(&snap).expect("asset snapshot projects to a row");
    assert_eq!(row["kind"], "asset");
    assert_eq!(row["assets"]["amount"], "120000.00");
    assert_eq!(row["net_worth"]["amount"], "100000.00");
}

/// m1-cli 0.2.0's net worth lists the Invest line one row per account:
/// the Accounts view shows each with its name, and the designation rows
/// carry the account id as the number the owner can name.
#[test]
fn m1fs_accounts_by_account_carry_their_names_and_ids() {
    let snap: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/positions/m1f-ira-snapshot-by-account.json"
    ))
    .unwrap();
    let view = asset_view(snap.get("sources"));
    assert_eq!(view["accounts"][0]["name"], "Rollover (sample)");
    assert_eq!(view["accounts"][0]["type"], "ira_traditional");
    assert!(view["accounts"][4].get("name").is_none(), "Earn has none");
    let rows = account_rows(&snap).unwrap();
    assert_eq!(rows[0]["account_number"], "acct-1111");
    assert_eq!(rows[0]["name"], "Rollover (sample)");
    assert!(rows[3].get("account_number").is_none(), "the remainder row");
}

/// m1-cli's remainder row bounds the accounts its net worth did not
/// price — listed without a total, or not listed — and no other.
#[test]
fn m1fs_unpriced_bound_is_its_remainder_row() {
    let snap: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/positions/m1f-ira-snapshot-unpriced.json"
    ))
    .unwrap();
    let b = unpriced_bound(&snap).expect("m1f declares a bound");
    let cent = Some(Amount::from_cents(1));
    assert_eq!(b.remainder, Amount::from_cents(1));
    assert_eq!(b.proof_of_empty(None, Some("acct-4444")), cent);
    assert_eq!(b.proof_of_empty(None, Some(" acct-5555 ")), cent);
    assert_eq!(
        b.proof_of_empty(None, Some("acct-9999")),
        cent,
        "an account not listed"
    );
    assert_eq!(
        b.proof_of_empty(None, Some("acct-1111")),
        None,
        "a priced account"
    );
    assert_eq!(b.proof_of_empty(None, None), None, "an account with no id");
    // A balance its own feed reads needs no proof.
    assert_eq!(
        b.proof_of_empty(Some(Amount::ZERO), Some("acct-4444")),
        None
    );
    // Only the provider that declares one has a bound.
    let mut other = snap.clone();
    other["provider"] = json!("rhd");
    assert_eq!(unpriced_bound(&other), None);
    // Two remainder rows, or one with no readable total, bound nothing.
    let mut two = snap.clone();
    let rest = two["sources"]["net-worth/v1"]["accounts"][4].clone();
    two["sources"]["net-worth/v1"]["accounts"]
        .as_array_mut()
        .unwrap()
        .push(rest);
    assert_eq!(m1f_unpriced_bound(&two), None);
    let mut unreadable = snap;
    unreadable["sources"]["net-worth/v1"]["accounts"][4]["total"]["amount"] = json!("n/a");
    assert_eq!(m1f_unpriced_bound(&unreadable), None);
}

#[test]
fn assemble_stores_provider_dtos_verbatim_under_their_schema() {
    let snap = assemble(
        "nlnt",
        "2026-08-18",
        PositionKind::Debt,
        &[
            ("loan-summary/v1", summary("31000.00", "412.55", "31412.55")),
            ("loan-list/v1", loan_list()),
        ],
    );
    assert_eq!(snap["schema"], POSITION_SCHEMA);
    assert_eq!(snap["provider"], "nlnt");
    assert_eq!(snap["as_of"], "2026-08-18");
    assert_eq!(snap["kind"], "debt");
    // DTOs live verbatim under their own schema key.
    assert_eq!(
        snap["sources"]["loan-summary/v1"]["principal_balance"]["amount"],
        "31000.00"
    );
    assert_eq!(snap["sources"]["loan-list/v1"]["items"][0]["id"], "01");
}

#[test]
fn debt_view_surfaces_figures_and_flags_accrued_interest() {
    let snap = assemble(
        "nlnt",
        "2026-08-18",
        PositionKind::Debt,
        &[("loan-summary/v1", summary("31000.00", "412.55", "31412.55"))],
    );
    let row = provider_view(&snap).unwrap();
    assert_eq!(row["kind"], "debt");
    // The summary dates its figures the day before the pull.
    assert_eq!(row["as_of"], "2026-08-17");
    assert_eq!(row["captured_on"], "2026-08-18");
    assert_eq!(row["loan_count"], 4);
    assert_eq!(row["principal_balance"]["amount"], "31000.00");
    assert_eq!(row["accrued_interest"]["amount"], "412.55");
    assert_eq!(row["payoff_amount"]["amount"], "31412.55");
    assert_eq!(row["interest_rate"], "5.375%");
    assert_eq!(row["repayment_plan"], "SAVE");
    assert_eq!(row["next_payment"]["amount"]["amount"], "0.00");
    assert_eq!(row["next_payment"]["due_date"], "2026-09-15");
    // Positive accrued interest → a paydown candidate.
    assert_eq!(row["paydown_candidate"], true);
}

#[test]
fn zero_accrued_interest_is_not_a_paydown_candidate() {
    let snap = assemble(
        "nlnt",
        "2026-08-18",
        PositionKind::Debt,
        &[("loan-summary/v1", summary("31000.00", "0.00", "31000.00"))],
    );
    let row = provider_view(&snap).unwrap();
    assert_eq!(row["paydown_candidate"], false);
}

#[test]
fn schw_and_alp_register_as_per_symbol_asset_sources() {
    for cli in ["schw", "alp"] {
        let src = source_for(cli).unwrap_or_else(|| panic!("{cli} registered"));
        assert!(matches!(src.kind, PositionKind::Asset));
        assert!(src.commands.iter().any(|c| c.schema == "position-list/v1"));
    }
    // schw ALSO captures the account list — the cash/equity feed.
    let schw = source_for("schw").expect("registered");
    let accounts = schw
        .commands
        .iter()
        .find(|c| c.schema == "brokerage-account-list/v1")
        .expect("schw captures accounts list");
    assert_eq!(accounts.args, ["accounts", "list", "--json"]);
    // rhd carries BOTH feeds: totals for the Accounts view, symbols for
    // the holdings join.
    let rhd = source_for("rhd").expect("registered");
    let schemas: Vec<&str> = rhd.commands.iter().map(|c| c.schema).collect();
    assert!(schemas.contains(&"net-worth/v1"));
    assert!(schemas.contains(&"position-list/v1"));
}

#[test]
fn every_broker_on_the_brokerage_profile_registers_the_same_feeds() {
    for b in crate::brokerage::BROKERAGES {
        let src = source_for(b.cli).unwrap_or_else(|| panic!("{} registered", b.cli));
        assert!(matches!(src.kind, PositionKind::Asset));
        let argv: Vec<&[&str]> = src.commands.iter().map(|c| c.args).collect();
        assert_eq!(
            argv,
            [
                &["positions", "list", "--json"][..],
                &["accounts", "list", "--json"][..]
            ],
            "{}",
            b.cli
        );
        assert_eq!(src.account.is_some(), b.account.is_some(), "{}", b.cli);
    }
    // schw types no IRA; etrd and fid type each account from its list.
    assert!(matches!(
        source_for("schw").unwrap().ira,
        crate::ira_positions::IraRule::Untyped
    ));
    assert!(matches!(
        source_for("etrd").unwrap().ira,
        crate::ira_positions::IraRule::ByAccount(_)
    ));
    assert!(matches!(
        source_for("fid").unwrap().ira,
        crate::ira_positions::IraRule::ByAccount(_)
    ));
}

/// A brokerage-profile capture from the CLI's own DTOs
/// (tests/fixtures/brokerage/), as `tax pull` stores it.
fn brokerage_snap(provider: &str, positions: &str, accounts: &str) -> Value {
    assemble(
        provider,
        "2026-09-20",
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

fn etrd_snap() -> Value {
    brokerage_snap(
        "etrd",
        include_str!("../../tests/fixtures/brokerage/etrd-positions.json"),
        include_str!("../../tests/fixtures/brokerage/etrd-accounts.json"),
    )
}

pub(crate) fn fid_snap() -> Value {
    brokerage_snap(
        "fid",
        include_str!("../../tests/fixtures/brokerage/fid-positions.json"),
        include_str!("../../tests/fixtures/brokerage/fid-accounts.json"),
    )
}

#[test]
fn etrd_rows_carry_their_lots_their_account_and_an_unknown_basis_as_unknown() {
    let rows = per_symbol_rows(&etrd_snap()).expect("has the feed");
    let row = |symbol: &str| rows.iter().find(|r| r.symbol == symbol).unwrap();
    let m = |s: &str| Some(Amount::parse(s).unwrap());
    // The provider's total basis, not average × quantity.
    let dummy = row("DUMMY");
    assert_eq!(dummy.cost_basis, m("2500.00"));
    assert_eq!(dummy.unrealized, m("-500.00"));
    assert_eq!(dummy.account, AccountTax::Household);
    assert_eq!(dummy.as_of, None, "etrd is read live");
    let lots: Vec<(Option<&str>, Option<Amount>)> = dummy
        .lots
        .iter()
        .map(|l| (l.acquired.as_deref(), l.unrealized))
        .collect();
    assert_eq!(
        lots,
        [
            (Some("2025-03-02"), m("-500.00")),
            (Some("2026-08-03"), m("-100.00")),
            (Some("2026-09-01"), m("100.00")),
        ]
    );
    assert_eq!(dummy.lots[1].quantity.as_deref(), Some("5"));
    assert_eq!(dummy.lots[1].cost_basis, m("600.00"));
    assert_eq!(dummy.lots[1].market_value, m("500.00"));
    // No basis at E*TRADE: no cost, no gain, no lots — never zero cost.
    let fake = row("FAKE");
    assert!(!fake.basis_known);
    assert_eq!((fake.cost_basis, fake.unrealized), (None, None));
    assert!(fake.lots.is_empty());
    assert_eq!(fake.market_value, m("300.00"));
    // The option reads its total basis under its contract identity.
    let option = rows
        .iter()
        .find(|r| r.symbol.starts_with("DUMMY 2027-01-15"))
        .expect("the call, keyed by contract");
    assert_eq!(option.cost_basis, m("250.00"));
    assert_eq!(option.unrealized, m("-130.00"));
    // The Roth IRA's row is sheltered.
    assert_eq!(row("SAMPLE").account, AccountTax::Retirement);
}

#[test]
fn fid_rows_date_themselves_and_read_the_core_as_cash() {
    let rows = per_symbol_rows(&fid_snap()).expect("has the feed");
    assert!(rows
        .iter()
        .all(|r| r.as_of.as_deref() == Some("2026-09-18")));
    let at = |symbol: &str, account: AccountTax| {
        rows.iter()
            .find(|r| r.symbol == symbol && r.account == account)
            .unwrap_or_else(|| panic!("{symbol} {account:?}"))
    };
    let m = |s: &str| Some(Amount::parse(s).unwrap());
    let core = at("SPAXX", AccountTax::Household);
    assert_eq!(core.quantity, None);
    assert_eq!((core.cost_basis, core.unrealized), (m("250.00"), m("0.00")));
    let taxable = at("SAMPL", AccountTax::Household);
    assert_eq!(taxable.unrealized, m("-150.00"));
    assert!(taxable.lots.is_empty(), "fid publishes no lots");
    at("SAMPL", AccountTax::Retirement);
    // An account fid could not type is unstamped, never assumed taxable.
    at("TESTQ", AccountTax::Unstamped);
    // Each row's account tag keeps the accounts apart.
    let tags: BTreeSet<String> = fid_snap()["sources"]["position-list/v1"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(crate::stamps::brokerage_account)
        .map(|t| format!("{}:{}", t.number.unwrap(), t.kind))
        .collect();
    assert_eq!(
        tags,
        BTreeSet::from([
            "1111:individual".to_string(),
            "2222:ira_roth".to_string(),
            "4444:unknown".to_string()
        ])
    );
}

#[test]
fn a_brokerage_capture_totals_its_account_equity() {
    // Σ equity over the account list, cash included, IRAs included (a
    // net-worth figure): never equity plus the holdings again.
    let view = |snap: Value| asset_view(snap.get("sources"));
    let etrd = view(etrd_snap());
    assert_eq!(etrd["assets"]["amount"], "6627.00");
    assert_eq!(etrd["cash"]["amount"], "3400.00");
    assert_eq!(etrd["holdings_value"]["amount"], "3220.00");
    let fid = view(fid_snap());
    assert_eq!(fid["assets"]["amount"], "1404.00");
    assert_eq!(fid["accounts"].as_array().unwrap().len(), 3);
    assert_eq!(holding(&fid_snap()), Holding::Held);
}

/// The 529 plan's capture (tests/fixtures/brokerage/fpp-*.json): its
/// account is education savings in the Accounts view, never cash, and
/// its holdings are education-account rows — in no taxable join.
#[test]
fn a_529_capture_is_education_savings() {
    let snap = brokerage_snap(
        "fpp",
        include_str!("../../tests/fixtures/brokerage/fpp-positions.json"),
        include_str!("../../tests/fixtures/brokerage/fpp-accounts.json"),
    );
    let src = source_for("fpp").expect("fpp is a position source");
    assert!(matches!(src.cash, crate::cash::CashRule::NoCash));
    let view = asset_view(snap.get("sources"));
    assert_eq!(view["assets"]["amount"], "23760.00");
    assert_eq!(view["accounts"][0]["type"], "529");
    assert_eq!(view["accounts"][0]["savings"], EDUCATION_SAVINGS);
    let rows = account_rows(&snap).expect("lists its account");
    assert_eq!(rows[0]["savings"], EDUCATION_SAVINGS);
    let held = per_symbol_rows(&snap).expect("has the feed");
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].account, AccountTax::Education529);
    // fid's own accounts carry no such tag.
    let fid = asset_view(fid_snap().get("sources"));
    assert!(fid["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .all(|a| a.get("savings").is_none()));
}

#[test]
fn a_multi_loan_book_projects_the_balance_weighted_blended_rate() {
    // Two loans: $1,000 @ 2.760% and $3,000 @ 3.450%.
    let sources = serde_json::json!({
        "loan-summary/v1": { "principal_balance": { "amount": "4000.00", "currency": "USD" } },
        "loan-list/v1": { "items": [
            { "id": "AA", "interest_rate": "2.760%",
              "principal_balance": { "amount": "1000.00", "currency": "USD" } },
            { "id": "AB", "interest_rate": "3.450%",
              "principal_balance": { "amount": "3000.00", "currency": "USD" } }
        ]}
    });
    let v = debt_view(Some(&serde_json::json!(sources)));
    // (2.760×1000 + 3.450×3000) / 4000 = 3.2775 exactly — one formatting
    // home (amount::percent), shortest exact decimal.
    assert_eq!(v["interest_rate"], "3.2775%");
    assert_eq!(v["interest_rate_low"], "2.76%");
    assert_eq!(v["interest_rate_high"], "3.45%");
    assert!(v.get("interest_rate_partial").is_none());
    // A positive-balance loan with NO rate marks the blend partial.
    let partial = serde_json::json!({
        "loan-list/v1": { "items": [
            { "id": "AA", "interest_rate": "2.760%",
              "principal_balance": { "amount": "1000.00", "currency": "USD" } },
            { "id": "AB",
              "principal_balance": { "amount": "9000.00", "currency": "USD" } }
        ]}
    });
    let v = debt_view(Some(&partial));
    assert_eq!(v["interest_rate"], "2.76%");
    assert_eq!(v["interest_rate_partial"], true);
    // A summary-stated rate is authoritative — never overwritten.
    let stated = serde_json::json!({
        "loan-summary/v1": { "interest_rate": "5.375%" },
        "loan-list/v1": { "items": [
            { "id": "AA", "interest_rate": "2.760%",
              "principal_balance": { "amount": "1000.00", "currency": "USD" } }
        ]}
    });
    let v = debt_view(Some(&stated));
    assert_eq!(v["interest_rate"], "5.375%");
    assert!(v.get("interest_rate_low").is_none());
    assert!(v.get("interest_rate_high").is_none());
}

/// The projection → optimizer seam: a partial blend must arrive at the
/// machine consumer as `apr_partial`, not only at the display surfaces.
#[test]
fn a_partial_blend_reaches_the_optimizer_as_apr_partial() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(Backend::Mount(dir.path().to_path_buf()));
    let snap = serde_json::json!({
        "schema": POSITION_SCHEMA, "provider": "nlnt", "kind": "debt",
        "as_of": "2026-08-18",
        "sources": {
            "loan-summary/v1": {
                "principal_balance": { "amount": "10000.00", "currency": "USD" }
            },
            "loan-list/v1": { "items": [
                { "id": "AA", "interest_rate": "2.760%",
                  "principal_balance": { "amount": "1000.00", "currency": "USD" } },
                { "id": "AB",
                  "principal_balance": { "amount": "9000.00", "currency": "USD" } }
            ]}
        }
    });
    store
        .backend()
        .write_file(
            "positions/2026-08-18/nlnt.json",
            &serde_json::to_string(&snap).unwrap(),
        )
        .unwrap();
    let debts = debts(&store, None).expect("reads");
    assert_eq!(debts.len(), 1);
    assert_eq!(debts[0].treatment, InterestTreatment::StudentLoan);
    assert_eq!(debts[0].treatment_note, None);
    assert!(debts[0].apr.is_some());
    assert!(
        debts[0].apr_partial,
        "the partial marker must cross the seam"
    );
}

#[test]
fn key_figures_and_asset_view_share_the_holdings_projection() {
    let snap = serde_json::json!({
        "schema": POSITION_SCHEMA, "provider": "alp", "kind": "asset",
        "as_of": "2026-08-31",
        "sources": { "position-list/v1": { "items": [
            { "symbol": "SAMPA", "qty": "10",
              "market_value": { "amount": "1300.00", "currency": "USD" } }
        ]}}
    });
    let kf = key_figures(&snap);
    assert_eq!(kf["holdings_count"], 1);
    assert_eq!(kf["holdings_value"]["amount"], "1300.00");
    let av = asset_view(snap.get("sources"));
    assert_eq!(av["holdings_count"], kf["holdings_count"]);
    assert_eq!(av["holdings_value"], kf["holdings_value"]);
}

#[test]
fn asset_view_surfaces_holdings_figures_and_flags_partial_values() {
    let sources = serde_json::json!({
        "position-list/v1": { "schema": "position-list/v1", "items": [
            { "symbol": "SAMPA", "qty": "10",
              "market_value": { "amount": "1300.00", "currency": "USD" } },
            { "symbol": "SAMPC", "quantity": "5" },
            // A sub-cent provider valuation SUMS (rounded once) — it used
            // to be dropped and counted as an unvalued row.
            { "symbol": "SAMPB", "qty": "10",
              "market_value": { "amount": "1234.5678", "currency": "USD" } }
        ]}
    });
    let v = asset_view(Some(&sources));
    assert_eq!(v["holdings_count"], 3);
    assert_eq!(v["holdings_value"]["amount"], "2534.57");
    // Partial reflects only the genuinely unvalued row.
    assert_eq!(v["holdings_value_partial"], true);
}

/// A Schwab snapshot with BOTH feeds: two accounts (a margin account
/// holding the symbols + cash, and a cash-only account with no
/// positions). `assets` is Σ equity — equity already contains the
/// holdings and the cash — and the per-symbol `holdings_value` stays
/// informational beside it: the invariant is that the two never stack.
fn schw_sources(with_positions: bool) -> Value {
    let positions = if with_positions {
        json!([
            { "symbol": "XYZ", "quantity": "10",
              "market_value": { "amount": "1250.00", "currency": "USD" } },
            { "symbol": "ABC", "quantity": "6",
              "market_value": { "amount": "720.00", "currency": "USD" } }
        ])
    } else {
        json!([])
    };
    json!({
        "position-list/v1": { "schema": "position-list/v1", "items": positions },
        "brokerage-account-list/v1": { "schema": "brokerage-account-list/v1", "items": [
            { "id": "HASH1", "account_number": "****1111", "type": "MARGIN",
              "equity": { "amount": "2470.00", "currency": "USD" },
              "cash": { "amount": "500.00", "currency": "USD" } },
            { "id": "HASH2", "account_number": "****2222", "type": "CASH",
              "equity": { "amount": "1500.00", "currency": "USD" },
              "cash": { "amount": "1500.00", "currency": "USD" } }
        ]}
    })
}

#[test]
fn schwab_assets_are_the_account_equity_and_never_stack_the_holdings() {
    let sources = schw_sources(true);
    let v = asset_view(Some(&sources));
    // Σ equity across accounts, NOT equity + holdings (4440.00 would be
    // the double count).
    assert_eq!(v["assets"]["amount"], "3970.00");
    assert_eq!(v["cash"]["amount"], "2000.00");
    assert_eq!(v["holdings_count"], 2);
    assert_eq!(v["holdings_value"]["amount"], "1970.00");
    let assets = Amount::parse(v["assets"]["amount"].as_str().unwrap()).unwrap();
    let holdings = Amount::parse(v["holdings_value"]["amount"].as_str().unwrap()).unwrap();
    let cash = Amount::parse(v["cash"]["amount"].as_str().unwrap()).unwrap();
    // The margin account's equity is exactly its holdings + its cash:
    // the holdings are INSIDE `assets`, not beside it.
    assert_eq!(assets, holdings + cash);
    // Per-account rows in the shared `{ type, total, cash }` shape.
    let rows = v["accounts"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["type"], "MARGIN");
    assert_eq!(rows[0]["total"]["amount"], "2470.00");
    assert_eq!(rows[0]["cash"]["amount"], "500.00");
    assert_eq!(rows[1]["total"]["amount"], "1500.00");
    // The pull row carries the same headline figures (one projection).
    let snap = json!({
        "schema": POSITION_SCHEMA, "provider": "schw", "kind": "asset",
        "as_of": "2026-09-21", "sources": sources
    });
    let kf = key_figures(&snap);
    assert_eq!(kf["assets"], v["assets"]);
    assert_eq!(kf["cash"], v["cash"]);
    assert_eq!(kf["holdings_value"], v["holdings_value"]);
    assert!(kf.get("accounts").is_none(), "the pull row is a headline");
}

#[test]
fn a_cash_only_schwab_book_still_reaches_the_asset_total() {
    // No security positions at all (an invented book that is all cash) — before
    // the accounts feed this provider contributed NOTHING to "Total
    // assets"; now its cash is the equity.
    let sources = schw_sources(false);
    let v = asset_view(Some(&sources));
    assert_eq!(v["holdings_count"], 0);
    assert_eq!(v["holdings_value"]["amount"], "0.00");
    assert_eq!(v["assets"]["amount"], "3970.00");
    assert_eq!(v["cash"]["amount"], "2000.00");

    // A net-worth source that states `assets` is authoritative over the
    // account sum (no provider carries both today; the rule is fixed
    // here so one never stacks on the other).
    let mut both = schw_sources(false);
    both["net-worth/v1"] = json!({ "assets": { "amount": "9999.00", "currency": "USD" } });
    let v = asset_view(Some(&both));
    assert_eq!(v["assets"]["amount"], "9999.00");

    // An account row without `equity` withholds `assets` (a partial sum
    // would understate while looking complete); cash still sums.
    let mut partial = schw_sources(false);
    partial["brokerage-account-list/v1"]["items"][1]
        .as_object_mut()
        .unwrap()
        .remove("equity");
    let v = asset_view(Some(&partial));
    assert!(v.get("assets").is_none(), "{v}");
    assert_eq!(v["cash"]["amount"], "2000.00");
    assert_eq!(v["accounts"].as_array().unwrap().len(), 2);
}

#[test]
fn per_symbol_rows_types_the_family_shape_and_skips_cash() {
    let snap = serde_json::json!({
        "schema": POSITION_SCHEMA, "provider": "alp", "kind": "asset",
        "as_of": "2026-08-31",
        "sources": { "position-list/v1": { "items": [
            { "symbol": "SAMPA", "qty": "10",
              "market_value": { "amount": "1300.00", "currency": "USD" } },
            { "symbol": "SAMPB", "qty": "10",
              "market_value": { "amount": "1234.5678", "currency": "USD" } },
            { "symbol": "CURRENCY_USD", "qty": "1" }
        ]}}
    });
    let rows = per_symbol_rows(&snap).expect("has the feed");
    assert_eq!(rows.len(), 2, "cash is not a holding");
    assert_eq!(rows[0].provider, "alp");
    assert_eq!(rows[0].symbol, "SAMPA");
    assert_eq!(
        rows[0].market_value,
        Some(Amount::parse("1300.00").unwrap())
    );
    // A sub-cent provider valuation is rounded once, never dropped (which
    // used to mis-name the whole provider as value-less).
    assert_eq!(rows[1].symbol, "SAMPB");
    assert_eq!(
        rows[1].market_value,
        Some(Amount::parse("1234.57").unwrap())
    );
    // No cost fields in this feed: no basis, no unrealized figure.
    assert_eq!(rows[0].cost_basis, None);
    assert_eq!(rows[0].unrealized, None);
    // A net-worth-only snapshot is None — the join's "uncovered" case.
    let bare = serde_json::json!({
        "schema": POSITION_SCHEMA, "provider": "m1f", "kind": "asset",
        "sources": { "net-worth/v1": {} }
    });
    assert!(per_symbol_rows(&bare).is_none());
}

#[test]
fn per_symbol_rows_read_cost_and_unrealized_per_provider_shape() {
    let snap = |provider: &str, items: Value| {
        serde_json::json!({
            "schema": POSITION_SCHEMA, "provider": provider, "kind": "asset",
            "sources": { "position-list/v1": { "items": items } }
        })
    };
    let amt = |s: &str| Some(Amount::parse(s).unwrap());
    // alp: the provider's own unrealized figure wins over the derivation.
    let alp = per_symbol_rows(&snap(
        "alp",
        serde_json::json!([{ "symbol": "AAA", "qty": "10",
                "average_entry_price": { "amount": "100.25", "currency": "USD" },
                "unrealized_pl": { "amount": "-50.93", "currency": "USD" },
                "market_value": { "amount": "951.00", "currency": "USD" } }]),
    ))
    .unwrap();
    assert_eq!(alp[0].cost_basis, amt("1002.50"));
    assert_eq!(alp[0].unrealized, amt("-50.93"));
    // alp marks options by `asset_class`: never derived from the price.
    let alp_option = per_symbol_rows(&snap(
        "alp",
        serde_json::json!([{ "symbol": "AAA261218C00050000", "qty": "1",
                "asset_class": "us_option",
                "average_entry_price": { "amount": "2.00", "currency": "USD" },
                "market_value": { "amount": "50.00", "currency": "USD" } }]),
    ))
    .unwrap();
    assert_eq!(alp_option[0].cost_basis, None);
    assert_eq!(alp_option[0].unrealized, None);
    // schw: a bare-string average price; `open_pl` is the unrealized.
    let schw = per_symbol_rows(&snap(
        "schw",
        serde_json::json!([
            { "symbol": "BBB", "asset_type": "EQUITY", "quantity": "4",
              "average_price": "50.0000",
              "market_value": { "amount": "160.00", "currency": "USD" },
              "open_pl": { "amount": "-40.00", "currency": "USD" } },
            // An option: the per-share average price is never multiplied
            // by the contract count; only the provider figure is read.
            { "symbol": "BBB 261218C00050000", "asset_type": "OPTION",
              "quantity": "1", "average_price": "2.00",
              "market_value": { "amount": "50.00", "currency": "USD" },
              "open_pl": { "amount": "-150.00", "currency": "USD" } },
            { "symbol": "BBB 261218P00040000", "asset_type": "OPTION",
              "quantity": "1", "average_price": "2.00",
              "market_value": { "amount": "50.00", "currency": "USD" } }
        ]),
    ))
    .unwrap();
    assert_eq!(schw[0].cost_basis, amt("200.00"));
    assert_eq!(schw[0].unrealized, amt("-40.00"));
    assert_eq!(schw[1].cost_basis, None);
    assert_eq!(schw[1].unrealized, amt("-150.00"));
    // Option rows key by the canonical contract identity — the key the
    // trades lifts give the same contract — so a wash check can match.
    assert_eq!(schw[0].symbol, "BBB");
    assert_eq!(schw[1].symbol, "BBB 2026-12-18 call 50.00");
    assert_eq!(alp_option[0].symbol, "AAA 2026-12-18 call 50.00");
    assert_eq!(schw[2].unrealized, None, "an option never derives");
    // rhd: basis from the average buy price, but no value, so no unrealized.
    let rhd = per_symbol_rows(&snap(
        "rhd",
        serde_json::json!([{ "symbol": "CCC", "quantity": "5.000000",
                "average_buy_price": { "amount": "20.00", "currency": "USD" } }]),
    ))
    .unwrap();
    assert_eq!(rhd[0].cost_basis, amt("100.00"));
    assert_eq!(rhd[0].unrealized, None);
    // A provider outside the table: its keys are never read with another
    // feed's meaning, so the row carries no cost figures.
    let other = per_symbol_rows(&snap(
        "wfr",
        serde_json::json!([{ "symbol": "EEE", "quantity": "3",
                "average_price": "10.00",
                "market_value": { "amount": "20.00", "currency": "USD" },
                "open_pl": { "amount": "-10.00", "currency": "USD" } }]),
    ))
    .unwrap();
    assert_eq!(other[0].cost_basis, None);
    assert_eq!(other[0].unrealized, None);
    // A valued row with a basis and no provider figure derives it.
    let derived = per_symbol_rows(&snap(
        "alp",
        serde_json::json!([{ "symbol": "DDD", "qty": "2",
                "average_entry_price": { "amount": "30.00", "currency": "USD" },
                "market_value": { "amount": "45.00", "currency": "USD" } }]),
    ))
    .unwrap();
    assert_eq!(derived[0].unrealized, amt("-15.00"));
}

/// rhd's open option lots (`option-position-list/v1`) join the per-symbol
/// feed beside its equities, every figure the provider's own.
#[test]
fn rhd_option_lots_join_the_feed_under_their_contract_identity() {
    let options: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/positions/rhd-option-positions.json"
    ))
    .unwrap();
    let equities = serde_json::json!({ "schema": "position-list/v1", "items": [
        { "symbol": "SAMPL", "quantity": "5",
          "average_buy_price": { "amount": "20.00", "currency": "USD" } }
    ]});
    let snap = assemble(
        "rhd",
        "2026-10-01",
        PositionKind::Asset,
        &[
            ("position-list/v1", equities),
            (OPTION_POSITIONS_SCHEMA, options.clone()),
        ],
    );
    let rows = per_symbol_rows(&snap).expect("both feeds");
    let amt = |s: &str| Some(Amount::parse(s).unwrap());
    assert_eq!(rows.len(), 4, "one equity + three option lots");
    assert_eq!(rows[0].symbol, "SAMPL", "the shares keep the bare ticker");

    let call = &rows[1];
    assert_eq!(call.symbol, "SAMPL 2026-11-20 call 8.00");
    assert_eq!(call.quantity.as_deref(), Some("10"));
    assert_eq!(call.cost_basis, amt("1500.00"));
    assert_eq!(call.market_value, amt("1000.00"));
    assert_eq!(call.unrealized, amt("-500.00"));
    assert_eq!(call.account, AccountTax::Unreported);

    // A short reads negative quantity, basis and value; its P/L stands.
    let short = &rows[2];
    assert_eq!(short.symbol, "TESTF 2026-12-18 put 25.00");
    assert_eq!(short.quantity.as_deref(), Some("-2"));
    assert_eq!(short.cost_basis, amt("-300.00"));
    assert_eq!(short.market_value, amt("-100.00"));
    assert_eq!(short.unrealized, amt("200.00"));

    // No strike/type: the OCC symbol keys it the same canonical way; no
    // mark means no value and no P/L — unscreened, never a $0 loss.
    let bare = &rows[3];
    assert_eq!(bare.symbol, "SAMPL 2026-10-16 put 40.00");
    assert_eq!(bare.cost_basis, amt("100.00"));
    assert_eq!(bare.market_value, None);
    assert_eq!(bare.unrealized, None);

    // Without the OCC symbol either, the row never borrows the bare
    // ticker (which would match the shares' trades).
    let mut anon = options;
    anon["items"][2]
        .as_object_mut()
        .unwrap()
        .remove("occ_symbol");
    let only = assemble(
        "rhd",
        "2026-10-01",
        PositionKind::Asset,
        &[(OPTION_POSITIONS_SCHEMA, anon.clone())],
    );
    let rows = per_symbol_rows(&only).expect("the option feed alone is a feed");
    assert_eq!(
        rows[2].symbol,
        "SAMPL option 00000000-0000-4000-8000-0000000000b3"
    );

    // Two lots with no identity at all never fold into one holding.
    let mut twins = anon.clone();
    let mut second = twins["items"][2].clone();
    for lot in [&mut twins["items"][2], &mut second] {
        lot.as_object_mut().unwrap().remove("option_id");
    }
    twins["items"].as_array_mut().unwrap().push(second);
    let snap = assemble(
        "rhd",
        "2026-10-01",
        PositionKind::Asset,
        &[(OPTION_POSITIONS_SCHEMA, twins)],
    );
    let rows = per_symbol_rows(&snap).unwrap();
    assert_eq!(rows[2].symbol, "SAMPL option #3");
    assert_eq!(rows[3].symbol, "SAMPL option #4");
}

/// A snapshot whose capture skipped the option feed names the gap; one
/// without a `skipped` list names nothing.
#[test]
fn a_skipped_option_feed_is_typed_as_not_captured() {
    let mut snap = assemble("rhd", "2026-10-01", PositionKind::Asset, &[]);
    assert!(skipped_feeds(&snap, "rhd").is_empty());
    snap["skipped"] = serde_json::json!([
        OPTION_POSITIONS_SCHEMA,
        "other-list/v1",
        crate::accounts::ACCOUNT_LIST_SCHEMA
    ]);
    let feed = |f: &str| crate::estimate::holdings::Uncovered::FeedNotCaptured {
        provider: "rhd".into(),
        feed: f.into(),
    };
    // The account list lists no holdings, so its absence uncovers none;
    // a schema the registry does not declare is counted.
    assert_eq!(
        skipped_feeds(&snap, "rhd"),
        vec![feed("options"), feed("other-list/v1")]
    );
    snap["skipped"] = serde_json::json!([crate::accounts::ACCOUNT_LIST_SCHEMA]);
    assert!(skipped_feeds(&snap, "rhd").is_empty());
}

/// Only a feed that lists no holdings says so: every per-symbol feed
/// leaves holdings unscreened when it is skipped.
#[test]
fn only_the_account_lists_are_declared_holdings_free() {
    let free: Vec<(&str, &str)> = POSITION_SOURCES
        .iter()
        .flat_map(|s| s.commands.iter().map(move |c| (s.source_cli, c)))
        .filter(|(_, c)| !c.holdings)
        .map(|(cli, c)| (cli, c.schema))
        .collect();
    assert_eq!(
        free,
        [
            ("m1f", crate::accounts::ACCOUNT_LIST_SCHEMA),
            ("rhd", crate::accounts::ACCOUNT_LIST_SCHEMA)
        ]
    );
}

/// rhd's capture runs the option-positions command beside its equity
/// feeds — the registry row, not new control flow.
#[test]
fn rhd_captures_its_open_option_positions() {
    let rhd = source_for("rhd").unwrap();
    let cmd = rhd
        .commands
        .iter()
        .find(|c| c.schema == OPTION_POSITIONS_SCHEMA)
        .expect("rhd declares the option feed");
    assert_eq!(
        cmd.args,
        ["options", "positions", "--all-accounts", "--json"]
    );
    let holdings = rhd
        .commands
        .iter()
        .find(|c| c.schema == "position-list/v1")
        .expect("rhd declares its holdings");
    assert_eq!(
        holdings.args,
        ["positions", "list", "--all-accounts", "--json"]
    );
    assert!(
        rhd.account.is_some_and(|s| s.tag.is_some()),
        "rhd rows carry their account kind"
    );
}

#[test]
fn per_symbol_rows_read_the_m1f_shape_and_its_retirement_flag() {
    // m1-cli `positions list --json` rows (dummy values).
    let snap = serde_json::json!({
        "schema": POSITION_SCHEMA, "provider": "m1f", "kind": "asset",
        "as_of": "2026-09-23",
        "sources": { "position-list/v1": { "items": [
            { "symbol": "VTI", "quantity": "2.5",
              "market_value": { "amount": "300.00", "currency": "USD" },
              "cost_basis": { "amount": "250.00", "currency": "USD" },
              "cusip": "00000DUMMY", "account_id": "acct-sample-1",
              "registration": "INDIVIDUAL", "is_retirement": false },
            { "symbol": "VTI", "quantity": "1",
              "market_value": { "amount": "120.00", "currency": "USD" },
              "account_id": "acct-sample-2",
              "registration": "ROTH_IRA", "is_retirement": true }
        ]}}
    });
    let rows = per_symbol_rows(&snap).expect("has the feed");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].quantity.as_deref(), Some("2.5"));
    assert_eq!(rows[0].market_value, Some(Amount::parse("300.00").unwrap()));
    assert_eq!(rows[0].account, AccountTax::Household);
    assert_eq!(rows[1].account, AccountTax::Retirement);
    // m1f publishes the total cost basis; the unrealized figure derives.
    assert_eq!(rows[0].cost_basis, Some(Amount::parse("250.00").unwrap()));
    assert_eq!(rows[0].unrealized, Some(Amount::parse("50.00").unwrap()));
    assert_eq!(rows[1].cost_basis, None);

    // m1f stamps account tax status, so a row without the stamp is named,
    // never read as taxable.
    let unstamped = serde_json::json!({
        "schema": POSITION_SCHEMA, "provider": "m1f", "kind": "asset",
        "sources": { "position-list/v1": { "items": [
            { "symbol": "VTI", "quantity": "1", "registration": "INDIVIDUAL" }
        ]}}
    });
    assert_eq!(
        per_symbol_rows(&unstamped).unwrap()[0].account,
        AccountTax::Unstamped
    );
    // A non-stamping provider's rows are Unreported: assumed taxable, not read.
    let alp = serde_json::json!({
        "schema": POSITION_SCHEMA, "provider": "alp", "kind": "asset",
        "sources": { "position-list/v1": { "truncated": true, "items": [
            { "symbol": "SPY", "qty": "1" }
        ]}}
    });
    assert_eq!(
        per_symbol_rows(&alp).unwrap()[0].account,
        AccountTax::Unreported
    );
    assert!(per_symbol_capped(&alp));
    assert!(!per_symbol_capped(&unstamped));
}

#[test]
fn key_figures_are_the_paydown_triple() {
    let snap = assemble(
        "nlnt",
        "2026-08-18",
        PositionKind::Debt,
        &[("loan-summary/v1", summary("31000.00", "412.55", "31412.55"))],
    );
    let figs = key_figures(&snap);
    assert_eq!(figs["principal_balance"]["amount"], "31000.00");
    assert_eq!(figs["accrued_interest"]["amount"], "412.55");
    assert_eq!(figs["payoff_amount"]["amount"], "31412.55");
}

#[test]
fn paths_are_date_dir_then_provider() {
    assert_eq!(dir("2026-08-18"), "positions/2026-08-18");
    assert_eq!(rel("2026-08-18", "nlnt"), "positions/2026-08-18/nlnt.json");
}

#[test]
fn read_picks_the_latest_snapshot_per_provider() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    // Written out of order: the older date must not win.
    let older = assemble(
        "nlnt",
        "2026-06-01",
        PositionKind::Debt,
        &[("loan-summary/v1", summary("32000.00", "300.00", "32300.00"))],
    );
    let newer = assemble(
        "nlnt",
        "2026-08-18",
        PositionKind::Debt,
        &[("loan-summary/v1", summary("31000.00", "412.55", "31412.55"))],
    );
    write(&store, &rel("2026-06-01", "nlnt"), &older).unwrap();
    write(&store, &rel("2026-08-18", "nlnt"), &newer).unwrap();

    let out = read_positions(&store, None).unwrap();
    assert_eq!(out["count"], 1);
    let p = &out["providers"][0];
    assert_eq!(p["provider"], "nlnt");
    assert_eq!(p["captured_on"], "2026-08-18");
    assert_eq!(p["principal_balance"]["amount"], "31000.00");

    // A year filter narrows to that year's latest reading.
    let out = read_positions(&store, Some(2026)).unwrap();
    assert_eq!(out["providers"][0]["captured_on"], "2026-08-18");
    let out = read_positions(&store, Some(2025)).unwrap();
    assert_eq!(out["count"], 0);
}

#[test]
fn read_of_no_snapshots_is_empty_not_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    let out = read_positions(&store, None).unwrap();
    assert_eq!(out["count"], 0);
    assert!(out["providers"].as_array().unwrap().is_empty());
}

#[test]
fn a_non_snapshot_json_is_skipped() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    // Valid JSON, wrong (or no) schema — must not become a provider row.
    store
        .backend()
        .write_file(
            &rel("2026-07-01", "bogus"),
            &json!({ "provider": "bogus", "note": "hi" }).to_string(),
        )
        .unwrap();
    let good = assemble(
        "nlnt",
        "2026-08-01",
        PositionKind::Debt,
        &[("loan-summary/v1", summary("10000.00", "5.00", "10005.00"))],
    );
    write(&store, &rel("2026-08-01", "nlnt"), &good).unwrap();

    let out = read_positions(&store, None).unwrap();
    assert_eq!(out["count"], 1);
    assert_eq!(out["providers"][0]["provider"], "nlnt");
}

// ------------------------------------------- the emptied-account signal

pub(super) fn balance(assets: &str) -> Value {
    json!({
        "schema": "net-worth/v1",
        "assets": { "amount": assets, "currency": "USD" },
        "total": { "amount": assets, "currency": "USD" }
    })
}

fn book(symbols: &[&str]) -> Value {
    let items: Vec<Value> = symbols
        .iter()
        .map(|s| {
            json!({ "symbol": s, "quantity": "1",
                             "market_value": { "amount": "10.00", "currency": "USD" } })
        })
        .collect();
    json!({ "schema": "position-list/v1", "items": items })
}

pub(super) fn asset_snap(provider: &str, as_of: &str, sources: &[(&str, Value)]) -> Value {
    assemble(provider, as_of, PositionKind::Asset, sources)
}

#[test]
fn holding_reads_a_paid_off_debt_as_empty_and_a_live_one_as_held() {
    let snap = |p: &str, payoff: &str| {
        assemble(
            "nlnt",
            "2026-08-01",
            PositionKind::Debt,
            &[("loan-summary/v1", summary(p, "0.00", payoff))],
        )
    };
    assert_eq!(holding(&snap("0.00", "0.00")), Holding::Empty);
    assert_eq!(holding(&snap("0.40", "0.41")), Holding::Empty, "dust");
    assert_eq!(
        holding(&snap("0.00", "12.00")),
        Holding::Held,
        "payoff owed"
    );
    assert_eq!(holding(&snap("15000.00", "15020.00")), Holding::Held);
    // A debt snapshot with no summary states no principal.
    let bare = assemble("pmac", "2026-08-01", PositionKind::Debt, &[]);
    assert_eq!(holding(&bare), Holding::Unknown);
}

#[test]
fn holding_reads_an_asset_by_its_balance_and_its_book() {
    let at = "2026-08-01";
    assert_eq!(
        holding(&asset_snap("sfi", at, &[("net-worth/v1", balance("0.00"))])),
        Holding::Empty
    );
    assert_eq!(
        holding(&asset_snap("sfi", at, &[("net-worth/v1", balance("0.99"))])),
        Holding::Empty,
        "under a dollar is dust"
    );
    assert_eq!(
        holding(&asset_snap("sfi", at, &[("net-worth/v1", balance("1.00"))])),
        Holding::Held
    );
    assert_eq!(
        holding(&asset_snap(
            "m1f",
            at,
            &[("net-worth/v1", balance("-250.00"))]
        )),
        Holding::Held,
        "a negative balance is margin owed, not an empty account"
    );
    // A zero balance with a position still held is not empty.
    assert_eq!(
        holding(&asset_snap(
            "rhd",
            at,
            &[
                ("net-worth/v1", balance("0.00")),
                ("position-list/v1", book(&["XYZ"]))
            ]
        )),
        Holding::Held
    );
    assert_eq!(
        holding(&asset_snap(
            "rhd",
            at,
            &[
                ("net-worth/v1", balance("0.00")),
                ("position-list/v1", book(&[]))
            ]
        )),
        Holding::Empty
    );
    // An empty book with no balance feed says nothing about the cash.
    assert_eq!(
        holding(&asset_snap("alp", at, &[("position-list/v1", book(&[]))])),
        Holding::Unknown
    );
}

#[test]
fn the_trailing_run_stops_at_the_first_reading_that_is_not_empty() {
    use Holding::*;
    let run = trailing_empty_run(
        "sfi",
        [
            ("2026-09-30", Empty),
            ("2026-09-01", Empty),
            ("2026-08-15", Empty),
            ("2026-08-01", Held),
            ("2026-07-01", Empty),
        ],
    )
    .unwrap();
    assert_eq!(
        (run.since.as_str(), run.latest.as_str(), run.readings),
        ("2026-08-15", "2026-09-30", 3)
    );
    assert_eq!(run.span_days(), 46);
    assert!(trailing_empty_run("sfi", [("2026-09-30", Held), ("2026-09-01", Empty)]).is_none());
    assert!(trailing_empty_run("alp", [("2026-09-30", Unknown), ("2026-09-01", Empty)]).is_none());
    let one = trailing_empty_run("sfi", [("2026-01-01", Empty)]).unwrap();
    assert_eq!(one.span_days(), 0, "one reading spans no days, however old");
}

/// A snapshot that does not parse, or that is under another version of
/// the schema, is left out with a note on every read path; an absent one
/// and an unrelated file are not noted.
#[test]
fn an_unreadable_snapshot_is_noted_on_every_read_path() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    let put = |rel: &str, text: &str| store.backend().write_file(rel, text).unwrap();
    put("positions/2026-08-18/nlnt.json", "{ torn");
    put(
        "positions/2026-08-18/pmac.json",
        &json!({ "schema": "tax-position/v2", "provider": "pmac" }).to_string(),
    );
    put(
        "positions/2026-08-18/m1f.json",
        &json!({ "schema": "rules/v1" }).to_string(),
    );
    let wanted: Vec<(String, String)> = ["nlnt", "pmac", "m1f", "sfi"]
        .iter()
        .map(|p| ("2026-08-18".to_string(), p.to_string()))
        .collect();
    let expect = |store: &Store| {
        let notes = store.take_notes();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].starts_with("positions/2026-08-18/nlnt.json is not a readable"));
        assert!(notes[1].contains("is a tax-position/v2 snapshot"));
    };

    assert!(read_snapshots(&store, &wanted)
        .unwrap()
        .iter()
        .all(Option::is_none));
    expect(&store);
    for (date, p) in &wanted {
        assert!(read_snapshot(&store, date, p).unwrap().is_none());
    }
    expect(&store);
    let ahead = ReadAhead::read(&store, &wanted).unwrap();
    for (date, p) in &wanted {
        assert!(ahead.snapshot(&store, date, p).unwrap().is_none());
    }
    expect(&store);
    assert_eq!(read_positions(&store, None).unwrap()["count"], 0);
    expect(&store);
}

/// A mortgage is a rental's only when the household says so: its
/// servicer's entity names a rental property. Otherwise it reads as
/// non-deductible, the registry naming nothing for a servicer.
#[test]
fn a_mortgage_is_a_rental_s_when_its_entity_names_the_property() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    let snap = assemble(
        "pmac",
        "2026-08-18",
        PositionKind::Debt,
        &[("loan-summary/v1", mortgage_summary("200000.00"))],
    );
    write(&store, "positions/2026-08-18/pmac.json", &snap).unwrap();
    let read = |store: &Store| {
        let d = debts(store, None).unwrap();
        let view = read_positions(store, None).unwrap();
        (
            d[0].treatment,
            view["providers"][0]["interest_treatment"].clone(),
        )
    };
    let note = |store: &Store| debts(store, None).unwrap()[0].treatment_note.clone();
    assert_eq!(
        read(&store),
        (InterestTreatment::NonDeductible, Value::Null)
    );
    assert!(note(&store)
        .unwrap()
        .contains("set its entity's `property`"));

    let mut servicer = entity("servicer", "mortgage-servicer", "pmac", "active");
    store.save_entities(vec![servicer.clone()]).unwrap();
    assert_eq!(read(&store).0, InterestTreatment::NonDeductible);
    assert!(note(&store)
        .unwrap()
        .contains("set the entity `servicer`'s `property`"));

    servicer.property = Some("12 example".into());
    store.save_entities(vec![servicer.clone()]).unwrap();
    assert_eq!(
        read(&store),
        (InterestTreatment::RentalMortgage, json!("rental_mortgage"))
    );
    assert_eq!(note(&store), None, "keyed, no note");

    servicer.status = "closed".into();
    store.save_entities(vec![servicer]).unwrap();
    assert_eq!(read(&store).0, InterestTreatment::NonDeductible);
    assert!(note(&store).is_some());
    assert!(
        store.take_notes().is_empty(),
        "the note is the debt's, not the store's"
    );
}

// ------------------------------------------- the account-status policy

fn entity(id: &str, kind: &str, cli: &str, status: &str) -> Entity {
    Entity {
        id: id.into(),
        name: format!("Test {id}"),
        kind: kind.into(),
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
        owner: None,
        taxpayer_share: None,
        property: None,
        account: None,
    }
}

#[test]
fn the_age_threshold_follows_the_account_kind() {
    assert_eq!(age_threshold_days("brokerage"), Some(7));
    assert_eq!(age_threshold_days("retirement"), Some(7));
    assert_eq!(age_threshold_days("bank"), Some(14));
    assert_eq!(age_threshold_days("loan-servicer"), Some(35));
    assert_eq!(age_threshold_days("mortgage-servicer"), Some(35));
    assert_eq!(age_threshold_days("property"), Some(35));
    assert_eq!(age_threshold_days("utility"), None);
    let es = [
        entity("a", "bank", "sfi", "active"),
        entity("b", "brokerage", "sfi", "active"),
        entity("c", "brokerage", "wfr", "closed"),
        entity("d", "bank", "wfr", "active"),
        entity("e", "utility", "fpl", "active"),
    ];
    // The tightest cadence among the most-active linking entities.
    assert_eq!(age_threshold(&es, "sfi", "asset"), (7, "brokerage".into()));
    assert_eq!(age_threshold(&es, "wfr", "asset"), (14, "bank".into()));
    // No cadence kind, or no entity: the position-kind fallback.
    assert_eq!(age_threshold(&es, "fpl", "debt"), (35, "debt".into()));
    assert_eq!(age_threshold(&es, "alp", "asset"), (14, "asset".into()));
}

#[test]
fn the_verdict_gates_on_status_then_trades_then_span() {
    let run = |provider: &str, since: &str, trade: Option<&str>| EmptiedRun {
        provider: provider.into(),
        since: since.into(),
        latest: "2026-09-15".into(),
        readings: 2,
        trade_after: trade.map(String::from),
        trades_unread: None,
    };
    let es = [
        entity("a-bank", "bank", "sfi", "active"),
        entity("joint", "bank", "sfi", "active"),
        entity("gone", "bank", "sfi", "closed"),
        entity("a-broker", "brokerage", "rhd", "active"),
        entity("c-broker", "brokerage", "schw", "winding-down"),
    ];
    let ids = |v: WindDown| match v {
        WindDown::Suggested(found) => found.into_iter().map(|e| e.id).collect::<Vec<_>>(),
        other => panic!("not suggested: {other:?}"),
    };
    assert_eq!(
        ids(verdict(&run("sfi", "2026-08-01", None), &es)),
        ["a-bank", "joint"]
    );
    // Exactly the sustain span qualifies; a day less does not.
    assert!(matches!(
        verdict(&run("sfi", "2026-08-16", None), &es),
        WindDown::Suggested(_)
    ));
    assert_eq!(
        verdict(&run("sfi", "2026-08-17", None), &es),
        WindDown::TooShort { span_days: 29 }
    );
    assert_eq!(
        verdict(&run("rhd", "2026-08-01", Some("2026-08-20")), &es),
        WindDown::TradeAfter("2026-08-20".into())
    );
    // A trades capture that did not read rules nothing out.
    let mut unread = run("sfi", "2026-08-01", None);
    unread.trades_unread = Some(2026);
    let unread = verdict(&unread, &es);
    assert_eq!(
        unread,
        WindDown::TradesUnread {
            provider: "sfi".into(),
            year: 2026
        }
    );
    assert!(
        unread.reason().contains("trades/2026/sfi.json")
            && unread
                .reason()
                .contains("tax pull --year 2026 --only trades --provider sfi --force"),
        "{}",
        unread.reason()
    );
    assert_eq!(
        verdict(&run("schw", "2026-01-01", None), &es),
        WindDown::Inactive(EntityStatus::WindingDown)
    );
    assert_eq!(
        verdict(&run("alp", "2026-01-01", None), &es),
        WindDown::Unlinked
    );
}

/// The holdings evidence a snapshot gives the realized engine: equities
/// summed per symbol across rows, option positions only where a feed
/// carries them and every option row has its contract identity, an
/// unparseable quantity named unknown, and no evidence from a
/// page-capped or net-worth-only capture.
#[test]
fn held_book_keeps_each_tagged_account_apart() {
    let row = |symbol: &str, qty: &str, account: Option<(&str, &str, bool)>| {
        let mut row = json!({ "symbol": symbol, "quantity": qty });
        if let Some((number, kind, default)) = account {
            row["account_number"] = json!(number);
            row["account_kind"] = json!(kind);
            if default {
                row["account_default"] = json!(true);
            }
        }
        row
    };
    let snap = |items: Vec<Value>| {
        assemble(
            "rhd",
            "2026-10-01",
            PositionKind::Asset,
            &[("position-list/v1", json!({ "items": items }))],
        )
    };
    let book = held_book(
        &snap(vec![
            row("AAA", "5", Some(("SAMPLE01", "individual", true))),
            row("AAA", "3", Some(("SAMPLE02", "individual", false))),
            row("BBB", "2", Some(("SAMPLE03", "ira_roth", false))),
        ]),
        "2026-10-01",
    )
    .unwrap();
    assert!(book.tagged);
    assert!(book.default_accounts.contains("SAMPLE01"));
    assert_eq!(book.equities.get("AAA"), Some(&5_000_000));
    assert_eq!(
        book.accounts["SAMPLE02"].equities.get("AAA"),
        Some(&3_000_000)
    );
    assert_eq!(
        book.accounts["SAMPLE03"].equities.get("BBB"),
        Some(&2_000_000)
    );
    // A capture from before the tags is the default account's, untagged
    // — even when its rows name their account number.
    let legacy = held_book(
        &snap(vec![json!({ "symbol": "AAA", "quantity": "5",
                               "account_number": "SAMPLE01" })]),
        "2026-10-01",
    )
    .unwrap();
    assert!(!legacy.tagged);
    assert!(legacy.accounts.is_empty());
    assert_eq!(legacy.equities.get("AAA"), Some(&5_000_000));
    // The IRA row is stamped sheltered for the holdings join.
    let rows = per_symbol_rows(&snap(vec![row(
        "BBB",
        "2",
        Some(("SAMPLE03", "ira_roth", false)),
    )]))
    .unwrap();
    assert_eq!(rows[0].account, AccountTax::Retirement);
}

#[test]
fn held_book_reads_signed_quantities_and_option_coverage() {
    use crate::estimate::realized::UnverifiedReason;
    let at = || "2026-10-01".to_string();
    let equities = json!({ "items": [
            { "symbol": "AAA", "quantity": "5" },
            { "symbol": "AAA", "quantity": "2.5" },
            { "symbol": "BBB", "quantity": "lots" },
            { "symbol": "CURRENCY_USD", "quantity": "100" },
            { "symbol": "DDD", "quantity": "-2" }
        ] });
    let options: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/positions/rhd-option-positions.json"
    ))
    .unwrap();
    // rhd: the option feed captured → options covered, shorts negative.
    let snap = assemble(
        "rhd",
        "2026-10-01",
        PositionKind::Asset,
        &[
            ("position-list/v1", equities.clone()),
            (OPTION_POSITIONS_SCHEMA, options.clone()),
        ],
    );
    let book = held_book(&snap, "2026-10-01").unwrap();
    assert_eq!(book.equities.get("AAA"), Some(&7_500_000));
    assert_eq!(book.equities.get("DDD"), Some(&-2_000_000));
    assert!(book.unknown.contains("BBB"));
    assert!(!book.equities.contains_key("CURRENCY_USD"));
    let opts = book.options.expect("the option feed is evidence");
    assert!(!opts.is_empty());
    assert!(opts.keys().all(|k| k.contains(' ')));
    // An option row with no contract identity (no expiry, type, strike
    // or OCC symbol) could be any carried contract: no option lot is
    // checked against this capture.
    let mut unkeyed = options;
    let row = unkeyed["items"][0].as_object_mut().unwrap();
    for key in [
        "expiration_date",
        "option_type",
        "strike_price",
        "occ_symbol",
    ] {
        row.remove(key);
    }
    let snap = assemble(
        "rhd",
        "2026-10-01",
        PositionKind::Asset,
        &[
            ("position-list/v1", equities.clone()),
            (OPTION_POSITIONS_SCHEMA, unkeyed),
        ],
    );
    assert_eq!(
        held_book(&snap, "2026-10-01").unwrap().options,
        Err(UnverifiedReason::UnkeyedOptionRow { as_of: at() })
    );
    // rhd without its option feed: options unknown, not zero.
    let snap = assemble(
        "rhd",
        "2026-10-01",
        PositionKind::Asset,
        &[("position-list/v1", equities.clone())],
    );
    assert_eq!(
        held_book(&snap, "2026-10-01").unwrap().options,
        Err(UnverifiedReason::NoOptionFeed { as_of: at() })
    );
    // schw marks option rows in its per-symbol feed: covered, even empty.
    let snap = assemble(
        "schw",
        "2026-10-01",
        PositionKind::Asset,
        &[("position-list/v1", equities.clone())],
    );
    assert_eq!(
        held_book(&snap, "2026-10-01").unwrap().options,
        Ok(BTreeMap::new())
    );
    // A marked option row whose OCC symbol does not parse is unkeyed.
    let marked = json!({ "items": [
            { "symbol": "NOTOCC", "quantity": "1", "asset_type": "OPTION" }
        ] });
    let snap = assemble(
        "schw",
        "2026-10-01",
        PositionKind::Asset,
        &[("position-list/v1", marked)],
    );
    let book = held_book(&snap, "2026-10-01").unwrap();
    assert_eq!(
        book.options,
        Err(UnverifiedReason::UnkeyedOptionRow { as_of: at() })
    );
    assert!(book.equities.is_empty(), "never filed as an equity");
    // A page-capped feed would read unlisted symbols as sold.
    let mut capped = equities;
    capped["truncated"] = json!(true);
    let snap = assemble(
        "schw",
        "2026-10-01",
        PositionKind::Asset,
        &[("position-list/v1", capped)],
    );
    assert_eq!(
        held_book(&snap, "2026-10-01").unwrap_err(),
        UnverifiedReason::PageCapped { as_of: at() }
    );
    let snap = assemble(
        "wfr",
        "2026-10-01",
        PositionKind::Asset,
        &[("net-worth/v1", json!({ "items": [] }))],
    );
    assert_eq!(
        held_book(&snap, "2026-10-01").unwrap_err(),
        UnverifiedReason::NoPerSymbolFeed { as_of: at() }
    );
}

/// A feed that states a short's side apart from its quantity (alp's
/// `side: short`) reads negative for every per-symbol consumer; a
/// quantity the feed already signed stays as it is.
#[test]
fn a_short_stated_by_side_reads_negative() {
    let snap = assemble(
        "alp",
        "2026-10-01",
        PositionKind::Asset,
        &[(
            "position-list/v1",
            json!({ "items": [
                    { "symbol": "CCC", "qty": "3", "side": "short",
                      "average_entry_price": { "amount": "10.00", "currency": "USD" } },
                    { "symbol": "EEE", "qty": "-4", "side": "short" },
                    { "symbol": "FFF", "qty": "2", "side": "long" }
                ] }),
        )],
    );
    let rows = per_symbol_rows(&snap).unwrap();
    let qty = |s: &str| {
        rows.iter()
            .find(|r| r.symbol == s)
            .and_then(|r| r.quantity.clone())
    };
    assert_eq!(qty("CCC").as_deref(), Some("-3"));
    assert_eq!(qty("EEE").as_deref(), Some("-4"));
    assert_eq!(qty("FFF").as_deref(), Some("2"));
    // The holdings join's derived basis carries the same sign.
    let ccc = rows.iter().find(|r| r.symbol == "CCC").unwrap();
    assert_eq!(ccc.cost_basis, Some(Amount::parse("-30.00").unwrap()));
    let book = held_book(&snap, "2026-10-01").unwrap();
    assert_eq!(book.equities.get("CCC"), Some(&-3_000_000));
}

#[test]
fn a_directory_that_is_not_a_date_is_not_a_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    let snap = |as_of: &str| {
        assemble(
            "nlnt",
            as_of,
            PositionKind::Debt,
            &[("loan-summary/v1", summary("1000.00", "0.00", "1000.00"))],
        )
    };
    write(&store, &rel("2026-08-01", "nlnt"), &snap("2026-08-01")).unwrap();
    // A copy kept by hand sorts above every date.
    write(&store, "positions/backup/nlnt.json", &snap("2026-06-01")).unwrap();
    write(&store, "positions/2026-8-1x/nlnt.json", &snap("2026-06-01")).unwrap();
    let dated = dated(&store, None).unwrap();
    assert_eq!(dated.dates("nlnt"), ["2026-08-01"]);
    assert_eq!(latest_as_of(&store).unwrap()["nlnt"], "2026-08-01");
}

#[test]
fn the_latest_positions_payload_names_its_schema() {
    let tmp = tempfile::tempdir().unwrap();
    let out = read_positions(&store_at(tmp.path()), None).unwrap();
    assert_eq!(out["schema"], POSITIONS_SCHEMA);
    assert_eq!(POSITIONS_SCHEMA, "tax-positions/v1");
}

/// A provider whose newest capture is left out is named by every reader of
/// the latest captures, not read as holding nothing.
#[test]
fn a_left_out_newest_capture_is_named_by_every_reader() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    let put = |rel: &str, text: &str| store.backend().write_file(rel, text).unwrap();
    put("positions/2026-08-18/nlnt.json", "{ torn");
    put(
        "positions/2026-08-18/m1f.json",
        &json!({ "schema": "tax-position/v2", "provider": "m1f" }).to_string(),
    );
    // An older readable m1f capture does not stand in for the newest.
    let older = asset_snap(
        "m1f",
        "2026-08-01",
        &[("position-list/v1", book(&["SAMPLEA"]))],
    );
    write(&store, &rel("2026-08-01", "m1f"), &older).unwrap();
    // sfi's newest capture is another login's than the one its entity reads.
    let mut bank = entity("sfi-entity", "bank", "sfi", "active");
    bank.source_profile = Some("sample-2".into());
    // pmac's mortgage is a rental's, and its newest file is a newer version.
    let mut servicer = entity("servicer", "mortgage-servicer", "pmac", "active");
    servicer.property = Some("12 example".into());
    store.save_entities(vec![bank, servicer]).unwrap();
    put(
        "positions/2026-08-18/pmac.json",
        &json!({ "schema": "tax-position/v2", "provider": "pmac" }).to_string(),
    );
    let mut theirs = asset_snap("sfi", "2026-08-18", &[("net-worth/v1", balance("10.00"))]);
    theirs["profile"] = json!("sample-1");
    write(&store, &rel("2026-08-18", "sfi"), &theirs).unwrap();

    let latest = read_latest_snapshots(&store, None).unwrap();
    assert!(latest.snapshots.is_empty());
    let named: Vec<(&str, &str)> = latest
        .left_out
        .iter()
        .map(|l| (l.provider.as_str(), l.as_of.as_str()))
        .collect();
    assert_eq!(
        named,
        [
            ("m1f", "2026-08-18"),
            ("nlnt", "2026-08-18"),
            ("pmac", "2026-08-18"),
            ("sfi", "2026-08-18")
        ]
    );
    let why: Vec<&str> = latest.left_out.iter().map(|l| l.why.as_str()).collect();
    assert_eq!(
        why,
        ["other_version", "unparsed", "other_version", "other_login"]
    );

    let view = read_positions(&store, None).unwrap();
    assert_eq!(view["left_out"].as_array().unwrap().len(), 4);
    assert_eq!(view["left_out"][1]["code"], "unparsed");
    assert_eq!(
        view["left_out"][1]["reason"],
        "it is not a readable positions snapshot (it does not parse)"
    );

    let held = symbol_positions(&store).unwrap();
    let left_out = |i: usize| crate::estimate::holdings::Uncovered::CaptureLeftOut {
        provider: latest.left_out[i].provider.clone(),
        why: latest.left_out[i].why.reason(),
        remedy: latest.left_out[i].why.remedy(),
    };
    assert_eq!(held.uncovered, [left_out(0), left_out(3)]);

    // Each loan servicer is listed with nothing to rank and the cause, so
    // it is skipped by name; the rental's mortgage keeps its treatment.
    let debts = debts(&store, None).unwrap();
    let listed: Vec<_> = debts
        .iter()
        .map(|d| (d.provider.as_str(), d.apr, d.treatment))
        .collect();
    assert_eq!(
        listed,
        [
            ("nlnt", None, InterestTreatment::StudentLoan),
            ("pmac", None, InterestTreatment::RentalMortgage)
        ]
    );
    let cause = debts[1].left_out.as_deref().unwrap();
    assert!(
        cause.contains("tax-position/v2") && cause.contains("keep the file"),
        "{cause}"
    );
    store.take_notes();
}

/// Each reason a capture is left out has its own remedy: only a torn file
/// is lost, so only it is never kept.
#[test]
fn a_left_out_captures_remedy_follows_its_reason() {
    let torn = LeftOutWhy::Unparsed.remedy();
    assert!(torn.contains("restore the file"), "{torn}");
    let newer = LeftOutWhy::OtherVersion("tax-position/v2".into()).remedy();
    assert!(newer.contains("keep the file") && newer.contains("update this reader"));
    assert!(!newer.contains("remove"), "{newer}");
    let sentence = "it is now read with profile `sample-2` — run `tax entities update`";
    assert_eq!(LeftOutWhy::OtherLogin(sentence.into()).remedy(), sentence);
    // The holdings join says the same.
    let note = crate::estimate::holdings::analyze(
        &[],
        &[],
        &[crate::estimate::holdings::Uncovered::CaptureLeftOut {
            provider: "m1f".into(),
            why: LeftOutWhy::OtherVersion("tax-position/v2".into()).reason(),
            remedy: newer.clone(),
        }],
        &[],
    )
    .unwrap()
    .notes
    .into_iter()
    .find(|n| n.contains("left out"))
    .unwrap();
    assert!(note.ends_with(&newer), "{note}");
}

/// A read of dated captures keeps why each one does not read.
#[test]
fn a_dated_read_names_why_each_capture_does_not_read() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    let put = |rel: &str, text: &str| store.backend().write_file(rel, text).unwrap();
    put(
        "positions/2027-01-02/m1f.json",
        &json!({ "schema": "tax-position/v2", "provider": "m1f" }).to_string(),
    );
    put("positions/2027-01-02/rhd.json", "{ torn");
    let wanted: Vec<(String, String)> = ["m1f", "rhd", "sfi"]
        .iter()
        .map(|p| ("2027-01-02".to_string(), p.to_string()))
        .collect();
    let read = read_snapshots_why(&store, &wanted).unwrap();
    let codes: Vec<&str> = read
        .iter()
        .map(|r| r.as_ref().map_or_else(LeftOutWhy::as_str, |_| "read"))
        .collect();
    assert_eq!(codes, ["other_version", "unparsed", "not_a_snapshot"]);
    store.take_notes();
}
