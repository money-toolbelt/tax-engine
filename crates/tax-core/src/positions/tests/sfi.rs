use super::*;

/// sfi's capture: SoFi's bank net worth, and beside it the Invest
/// holdings, read as any broker's: each row stamped by its account, the
/// option under its contract identity, the lots as SoFi serves them. The
/// Invest feed is supplementary, so an sfi without `invest` keeps the
/// bank figures.
#[test]
fn sfi_reads_invest_holdings_beside_the_bank_net_worth() {
    let src = source_for("sfi").expect("registered");
    let argv: Vec<(&[&str], bool)> = src.commands.iter().map(|c| (c.args, c.required)).collect();
    assert_eq!(
        argv,
        [
            (&["net-worth", "--json"][..], true),
            (&["invest", "positions", "list", "--json"][..], false)
        ]
    );
    assert!(src.commands[1].holdings);
    assert!(src.account.is_some_and(|a| a.tag.is_some()));
    let snap = asset_snap(
        "sfi",
        "2026-12-14",
        &[
            ("net-worth/v1", balance("4321.00")),
            (
                "position-list/v1",
                serde_json::from_str(include_str!(
                    "../../../tests/fixtures/brokerage/sfi-positions.json"
                ))
                .unwrap(),
            ),
        ],
    );
    let rows = per_symbol_rows(&snap).expect("has the feed");
    let m = |s: &str| Some(Amount::parse(s).unwrap());
    let shares = rows.iter().find(|r| r.symbol == "LMNO").unwrap();
    assert_eq!(shares.cost_basis, m("330.00"));
    assert_eq!(shares.unrealized, m("33.00"));
    assert_eq!(shares.account, AccountTax::Household);
    assert_eq!(shares.lots.len(), 2);
    assert_eq!(shares.lots[1].acquired.as_deref(), Some("2026-10-01"));
    let put = rows
        .iter()
        .find(|r| r.symbol.starts_with("QRS1 2030-12-20"))
        .expect("the put, keyed by contract");
    assert_eq!(put.cost_basis, m("-180.00"));
    // The bank's net worth stays the snapshot's asset figure.
    let view = views::asset_view(snap.get("sources"));
    assert_eq!(view["assets"]["amount"], "4321.00");
    assert_eq!(view["holdings_value"]["amount"], "333.00");
}
