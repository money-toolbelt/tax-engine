use super::super::tests::{amt, trade};
use super::super::*;
use super::*;

fn book(provider: &str, trades: Vec<Trade>) -> ProviderTrades {
    ProviderTrades {
        provider: provider.into(),
        trades,
        ..ProviderTrades::default()
    }
}

fn transfer(date: &str, symbol: &str, qty: &str) -> Trade {
    let mut t = trade(date, symbol, qty, "0", Effect::Transfer);
    t.signing = CashSigning::DerivedAtLift;
    t.transfer = Some(TransferLeg::default());
    t
}

fn in_account(mut t: Trade, account: &str) -> Trade {
    t.account = Some(account.into());
    t
}

#[test]
fn rows_naming_an_account_split_into_its_own_book() {
    let source = book(
        "brk",
        vec![
            trade("2026-02-01", "AAA", "1", "-10", Effect::Infer),
            in_account(trade("2026-02-02", "AAA", "2", "-20", Effect::Infer), "X1"),
        ],
    );
    let books = split_accounts(&[source]);
    assert_eq!(books.len(), 2);
    assert_eq!(books[0].provider, "brk");
    assert_eq!(books[0].trades.len(), 1);
    assert_eq!(books[1].provider, "brk:X1");
    assert_eq!(books[1].trades[0].quantity, parse_qty("2").unwrap());
}

#[test]
fn each_book_carries_its_label_and_none_shows_the_account_number() {
    let mut source = book(
        "brk",
        vec![
            trade("2026-02-01", "AAA", "1", "-10", Effect::Infer),
            in_account(
                trade("2026-02-02", "AAA", "2", "-20", Effect::Infer),
                "ACCT0001",
            ),
            in_account(
                trade("2026-02-03", "AAA", "3", "-30", Effect::Infer),
                "ACCT0002",
            ),
        ],
    );
    source.label = Some("Sample Broker".into());
    source.account_labels.insert(
        "ACCT0001".into(),
        "Sample Broker · Nickname (sample)".into(),
    );
    let books = split_accounts(std::slice::from_ref(&source));
    let labels: Vec<Option<&str>> = books.iter().map(|b| b.label.as_deref()).collect();
    assert_eq!(
        labels,
        [
            Some("Sample Broker"),
            Some("Sample Broker · Nickname (sample)"),
            // An account no reader labelled: its last four digits.
            Some("Sample Broker · account …0002"),
        ]
    );
    let r = compute(&[source], "2026-03-01");
    assert_eq!(r.label("brk:ACCT0001"), "Sample Broker · Nickname (sample)");
    assert_eq!(r.label("brk:ACCT0002"), "Sample Broker · account …0002");
    assert_eq!(r.label("brk"), "Sample Broker");
    // A book the year never saw falls back the same way.
    assert_eq!(r.label("brk:ACCT0009"), "brk · account …0009");
}

#[test]
fn a_recorded_pair_links_across_books_within_the_window() {
    let mut books = vec![
        book("one", vec![transfer("2026-03-02", "AAA", "-5")]),
        book(
            "two",
            vec![
                // Wrong quantity, then out of the window: neither links.
                transfer("2026-03-03", "AAA", "4"),
                transfer("2026-04-01", "AAA", "5"),
                transfer("2026-03-05", "AAA", "5"),
            ],
        ),
    ];
    assert_eq!(link(&mut books), 1);
    let link_of = |t: &Trade| t.transfer.as_ref().and_then(|l| l.link);
    assert_eq!(link_of(&books[0].trades[0]), Some(0));
    assert_eq!(link_of(&books[1].trades[2]), Some(0));
    assert_eq!(link_of(&books[1].trades[0]), None);
    assert_eq!(replay_order(&books), vec![0, 1]);
}

#[test]
fn a_receipt_is_inferred_from_a_sale_with_no_lot() {
    let mut books = vec![
        book(
            "two",
            vec![trade("2026-03-09", "AAA", "-5", "60", Effect::Infer)],
        ),
        book(
            "one",
            vec![
                trade("2026-01-05", "AAA", "5", "-50", Effect::Infer),
                transfer("2026-03-02", "AAA", "-5"),
            ],
        ),
    ];
    assert_eq!(link(&mut books), 1);
    let received = &books[0].trades[0];
    assert_eq!(received.effect, Effect::Transfer);
    assert_eq!(received.date, "2026-03-02");
    assert_eq!(received.quantity, parse_qty("5").unwrap());
    assert!(received.transfer.as_ref().is_some_and(|l| l.inferred));
    // The sender replays first.
    assert_eq!(replay_order(&books), vec![1, 0]);
}

#[test]
fn no_evidence_leaves_the_transfer_unlinked() {
    let mut books = vec![
        book("one", vec![transfer("2026-03-02", "AAA", "-5")]),
        book(
            "two",
            vec![
                // A sale covered by the book's own buy: no evidence.
                trade("2026-03-04", "AAA", "1", "-10", Effect::Infer),
                trade("2026-03-05", "AAA", "-1", "11", Effect::Infer),
            ],
        ),
    ];
    assert_eq!(link(&mut books), 0);
}

/// Shares an assignment delivered are the book's: a sale of them is no
/// evidence of a transfer in, so another book's transfer out is not
/// inferred into it.
#[test]
fn assigned_shares_are_no_evidence_of_a_transfer_in() {
    let mut assigned = trade("2026-02-20", "PUTX", "1", "0", Effect::Infer);
    assigned.delivery = Some(Delivery {
        symbol: "AAA".into(),
        quantity: parse_qty("100").unwrap(),
        net_amount: amt("-1000.00"),
    });
    let mut books = vec![
        book(
            "two",
            vec![
                assigned,
                trade("2026-03-09", "AAA", "-100", "1100", Effect::Infer),
            ],
        ),
        book(
            "one",
            vec![
                trade("2026-01-05", "AAA", "100", "-500", Effect::Infer),
                transfer("2026-03-02", "AAA", "-100"),
            ],
        ),
    ];
    assert_eq!(link(&mut books), 0);
}

/// A date-only feed can list a day's sell before its buy: the day's end is
/// what counts, so that is no shortfall either.
#[test]
fn a_same_day_sell_listed_first_is_no_evidence() {
    let mut books = vec![
        book(
            "two",
            vec![
                trade("2026-03-09", "AAA", "-5", "60", Effect::Infer),
                trade("2026-03-09", "AAA", "5", "-50", Effect::Infer),
            ],
        ),
        book(
            "one",
            vec![
                trade("2026-01-05", "AAA", "5", "-50", Effect::Infer),
                transfer("2026-03-02", "AAA", "-5"),
            ],
        ),
    ];
    assert_eq!(link(&mut books), 0);
}

/// A contract a book wrote and let expire is closed by the expiration, so
/// the book's later positions capture shows no shortfall in it, also when it
/// was written on its expiry day and the feed lists the expiration first.
#[test]
fn an_expired_written_contract_is_no_evidence() {
    for (written_on, listed_first) in [("2026-02-02", false), ("2026-03-20", true)] {
        assert_eq!(expired_written(written_on, listed_first), 0, "{written_on}");
    }
}

fn expired_written(written_on: &str, listed_first: bool) -> usize {
    let sym = "XYZ 2026-03-20 call 50.00";
    let mut written = trade(written_on, sym, "-1", "100", Effect::Opening);
    written.expires = Some("2026-03-20".into());
    let mut expired = trade("2026-03-20", sym, "1", "0", Effect::Expiration);
    expired.expires = Some("2026-03-20".into());
    // A date-only feed may list the expiration first on a shared day.
    let rows = if listed_first {
        vec![expired, written]
    } else {
        vec![written, expired]
    };
    let mut receiver = book("two", rows);
    receiver.history = Some(LotHistory {
        year: 2026,
        earlier: Vec::new(),
        gap: HistoryGap {
            year: 2025,
            cause: GapCause::Missing,
        },
        later: Vec::new(),
        next_year: NextYear::Missing,
        holdings: Holdings::Snapshot(HeldBook {
            as_of: "2026-04-01".into(),
            equities: Default::default(),
            options: Ok(Default::default()),
            unknown: Default::default(),
            accounts: Default::default(),
            tagged: false,
            default_accounts: Default::default(),
        }),
        feed_gaps: Vec::new(),
        earlier_wash_only: Vec::new(),
        later_wash_only: Vec::new(),
    });
    let mut books = vec![
        receiver,
        book(
            "one",
            vec![
                trade("2026-01-05", sym, "1", "-50", Effect::Opening),
                transfer("2026-03-25", sym, "-1"),
            ],
        ),
    ];
    link(&mut books)
}
