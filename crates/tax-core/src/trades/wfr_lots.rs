//! Wealthfront's tax lots read as trades (wealthfront-cli 0.4.0:
//! `wfr lots closed|open --all-accounts --json`, `closed-tax-lot-list/v1`
//! and `open-tax-lot-list/v1`, wealthfront-cli docs/api.md §4.1).
//!
//! Wealthfront publishes no trade feed. Its two tax-lot exports name every
//! lot it sold, with the day the shares were acquired and the day they were
//! sold, and every lot it still holds. A closed lot reads as a purchase on
//! its acquired day and a sale of the same shares on its sold day; an open
//! lot as a purchase. Each sale names its own lot ([`LotRef`]), so the
//! replay books Wealthfront's basis and holding period rather than first in,
//! first out, and the wash pass sees every purchase in every account, an
//! IRA's included.
//!
//! The exports answer every year at once, so the feeds are year-scoped
//! ([`super::TradeCommand::whole_history`]): a capture keeps the purchases
//! and sales dated in its own year.
//!
//! Wealthfront's cost basis carries no wash-sale adjustment (the export has
//! no such column), so the wash pass applies § 1091 to its sales as to any
//! other brokerage's.

use serde_json::Value;

use super::lift::Lifted;
use crate::estimate::amount::Amount;
use crate::estimate::realized::{self, CashSigning, Effect, LotRef, Trade};

/// The schema `wfr lots closed --json` answers.
pub(super) const CLOSED_SCHEMA: &str = "closed-tax-lot-list/v1";
/// The schema `wfr lots open --json` answers.
pub(super) const OPEN_SCHEMA: &str = "open-tax-lot-list/v1";

/// What a closed and an open lot share: the account, the instrument, the
/// day acquired, the shares and their cost.
struct LotRow<'a> {
    symbol: &'a str,
    acquired: &'a str,
    quantity: i64,
    basis: Amount,
    /// The lot's account, instrument, day, shares and cost, the numbers
    /// as parsed (millionths of a share, cents), so a re-listing that
    /// formats them otherwise (`10` or `10.0`) keeps the key: the key its
    /// purchase and its sale share, and an open lot read in an earlier
    /// year's capture shares it with its whole sale later.
    identity: String,
}

impl<'a> LotRow<'a> {
    fn read(row: &'a Value) -> Option<LotRow<'a>> {
        let symbol = text(row, "symbol")?;
        let acquired = day(row, "acquired")?;
        let qty = text(row, "quantity")?;
        let cost = text(row, "cost_basis")?;
        let quantity = realized::parse_qty(qty).filter(|q| *q > 0)?;
        let basis = Amount::parse(cost).ok().filter(|b| !b.is_negative())?;
        let account = text(row, "account_id").unwrap_or_default();
        Some(LotRow {
            symbol,
            acquired,
            quantity,
            basis,
            identity: format!(
                "{account}|{}|{acquired}|{quantity}|{}",
                symbol.to_ascii_uppercase(),
                basis.cents()
            ),
        })
    }

    fn trade(&self, date: &str, quantity: i64, cash: Amount, effect: Effect) -> Trade {
        Trade {
            date: date.to_string(),
            time: None,
            symbol: self.symbol.to_ascii_uppercase(),
            quantity,
            net_amount: cash,
            effect,
            valid: true,
            expires: None,
            // The figures are the export's own, signed here by side: a
            // purchase pays its basis, a sale receives its proceeds.
            signing: CashSigning::Raw,
            delivery: None,
            // Set from the row's account tag by the reader.
            account: None,
            transfer: None,
            split: None,
            restated: None,
            lot: Some(LotRef {
                key: self.identity.clone(),
                acquired: self.acquired.to_string(),
                // A sale names the basis of the shares it closes.
                cost: (effect == Effect::Closing).then_some(self.basis),
                // The exports list a purchase's sold part apart from its
                // held part.
                split_purchase: true,
            }),
        }
    }
}

/// What names a lot row, for telling a repeat from another lot: the
/// identifying fields as they stand, never the valuations
/// (`market_value`, `unrealized_gain`) that move between reads.
pub(super) fn lot_key(row: &Value) -> String {
    [
        "account_id",
        "symbol",
        "acquired",
        "closed",
        "quantity",
        "cost_basis",
        "proceeds",
    ]
    .iter()
    .map(|k| row.get(*k).map_or_else(String::new, Value::to_string))
    .collect::<Vec<_>>()
    .join("|")
}

/// A closed lot: its purchase, then its sale, naming the one lot.
pub(super) fn lift_closed_lot(row: &Value) -> Lifted {
    let Some(lot) = LotRow::read(row) else {
        return Lifted::Malformed;
    };
    if adjusted(row) {
        return Lifted::Malformed;
    }
    let (Some(closed), Some(proceeds)) = (
        day(row, "closed"),
        text(row, "proceeds").and_then(|p| Amount::parse(p).ok()),
    ) else {
        return Lifted::Malformed;
    };
    if proceeds.is_negative() || closed < lot.acquired || !unadjusted(row, proceeds, lot.basis) {
        return Lifted::Malformed;
    }
    let buy = lot.trade(lot.acquired, lot.quantity, -lot.basis, Effect::Opening);
    let sell = lot.trade(closed, -lot.quantity, proceeds, Effect::Closing);
    Lifted::Legs {
        trades: vec![buy, sell],
        estimated: None,
    }
}

/// How far the export's own gain may sit from proceeds less basis: its
/// gain is rounded from unrounded figures, a few cents apart at most in the
/// exports read so far.
const GAIN_ROUNDING: Amount = Amount::from_cents(100);

/// Whether a closed lot's figures agree with each other: its gain is
/// proceeds less basis, within [`GAIN_ROUNDING`]. A consistency guard, not
/// the guarantee: the basis is unadjusted because wealthfront-cli 0.4.0's
/// export (docs/api.md §4.1, pinned by its schema strings) carries no
/// wash-sale adjustment, and an export that adjusted the basis and
/// recomputed the gain from it would pass. [`adjusted`] catches an export
/// that grows an adjustment field. A row with no gain is read as it stands.
fn unadjusted(row: &Value, proceeds: Amount, basis: Amount) -> bool {
    let Some(gain) = text(row, "realized_gain").and_then(|g| Amount::parse(g).ok()) else {
        return true;
    };
    (gain - (proceeds - basis)).abs() <= GAIN_ROUNDING
}

/// The fields a tax-lot row carries (wealthfront-cli 0.4.0, docs/api.md
/// §4.1), closed and open alike.
const LOT_FIELDS: &[&str] = &[
    "account_id",
    "account_type",
    "symbol",
    "name",
    "acquired",
    "closed",
    "quantity",
    "cost_basis",
    "proceeds",
    "realized_gain",
    "market_value",
    "unrealized_gain",
];

/// Whether a row carries a field outside [`LOT_FIELDS`] that names an
/// adjustment (`wash`, `adjust`, `disallow`) with a value other than
/// nothing or zero: an export whose basis may already carry § 1091, which
/// the wash pass would then apply a second time. The row is malformed, and
/// counted, rather than booked.
fn adjusted(row: &Value) -> bool {
    let Some(fields) = row.as_object() else {
        return false;
    };
    fields.iter().any(|(key, value)| {
        let key = key.to_ascii_lowercase();
        let names_one = ["wash", "adjust", "disallow"]
            .iter()
            .any(|word| key.contains(word));
        let empty = match value {
            Value::Null => true,
            Value::Bool(b) => !b,
            Value::Number(n) => n.as_f64() == Some(0.0),
            Value::String(s) => s.trim().is_empty() || Amount::parse(s).is_ok_and(|a| a.is_zero()),
            _ => false,
        };
        !LOT_FIELDS.contains(&key.as_str()) && names_one && !empty
    })
}

/// An open lot: its purchase.
pub(super) fn lift_open_lot(row: &Value) -> Lifted {
    let Some(lot) = LotRow::read(row) else {
        return Lifted::Malformed;
    };
    if adjusted(row) {
        return Lifted::Malformed;
    }
    Lifted::Trade(lot.trade(lot.acquired, lot.quantity, -lot.basis, Effect::Opening))
}

fn text<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    row.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// An ISO `YYYY-MM-DD` day, as wfr writes every date.
fn day<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    text(row, key).filter(|d| crate::core::time::iso_days(d).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn closed() -> Value {
        json!({
            "account_id": "ACCT-XXXX-0001", "account_type": "JOINT", "symbol": "aaaa",
            "acquired": "2026-03-02", "closed": "2026-04-15", "quantity": "2.5",
            "cost_basis": "100.00", "proceeds": "90.00", "realized_gain": "-10.00"
        })
    }

    #[test]
    fn a_closed_lot_is_its_purchase_and_its_sale_naming_one_lot() {
        let Lifted::Legs { trades, estimated } = lift_closed_lot(&closed()) else {
            panic!("a closed lot lifts to two trades");
        };
        assert!(estimated.is_none());
        let [buy, sell] = trades.as_slice() else {
            panic!("two trades");
        };
        assert_eq!(
            (buy.date.as_str(), sell.date.as_str()),
            ("2026-03-02", "2026-04-15")
        );
        assert_eq!((buy.quantity, sell.quantity), (2_500_000, -2_500_000));
        assert_eq!(buy.net_amount, Amount::parse("-100.00").unwrap());
        assert_eq!(sell.net_amount, Amount::parse("90.00").unwrap());
        assert_eq!(
            (buy.effect, sell.effect),
            (Effect::Opening, Effect::Closing)
        );
        assert_eq!(buy.symbol, "AAAA");
        let (bought, sold) = (buy.lot.as_ref().unwrap(), sell.lot.as_ref().unwrap());
        assert_eq!(bought.key, sold.key);
        assert_eq!(
            (bought.cost, sold.cost),
            (None, Some(Amount::parse("100.00").unwrap()))
        );
        assert_eq!(buy.lot.as_ref().unwrap().acquired, "2026-03-02");
    }

    /// An open lot's key is its identity, so a later year's sale of the
    /// whole lot finds the purchase an earlier year's capture read as open.
    #[test]
    fn an_open_lot_is_a_purchase_keyed_as_its_whole_sale_would_be() {
        let mut row = closed();
        row.as_object_mut().unwrap().remove("closed");
        row.as_object_mut().unwrap().remove("proceeds");
        let Lifted::Trade(buy) = lift_open_lot(&row) else {
            panic!("an open lot lifts to one trade");
        };
        assert_eq!(buy.quantity, 2_500_000);
        assert_eq!(buy.effect, Effect::Opening);
        assert_eq!(buy.lot.as_ref().unwrap().cost, None);
        let Lifted::Legs { trades, .. } = lift_closed_lot(&closed()) else {
            panic!("legs");
        };
        let sale = trades[1].lot.as_ref().unwrap();
        assert_eq!(sale.key, buy.lot.as_ref().unwrap().key);
        assert_eq!(sale.cost, Some(Amount::parse("100.00").unwrap()));
    }

    /// A row that grows an adjustment field with a value is malformed, on
    /// either feed; one that is empty or zero is read.
    /// The key reads the numbers, not their spelling: a re-listing that
    /// writes `2.50` shares or `100.0` cost names the same lot.
    #[test]
    fn a_lots_key_is_its_numbers_not_their_spelling() {
        let key = |row: &Value| {
            let Lifted::Legs { trades, .. } = lift_closed_lot(row) else {
                panic!("legs");
            };
            trades[1].lot.clone().unwrap().key
        };
        let mut respelled = closed();
        respelled["quantity"] = json!("2.50");
        respelled["cost_basis"] = json!("100.0");
        assert_eq!(key(&closed()), key(&respelled));
        let mut other = closed();
        other["cost_basis"] = json!("100.01");
        other["realized_gain"] = json!("-10.01");
        assert_ne!(key(&closed()), key(&other));
    }

    #[test]
    fn a_row_carrying_an_adjustment_is_malformed() {
        let with = |key: &str, value: Value| {
            let mut row = closed();
            row[key] = value;
            row
        };
        for (key, value) in [
            ("wash_sale_adjustment", json!("12.00")),
            ("basisAdjustment", json!(3.5)),
            ("disallowed_loss", json!("1")),
        ] {
            assert!(
                matches!(
                    lift_closed_lot(&with(key, value.clone())),
                    Lifted::Malformed
                ),
                "{key}"
            );
            assert!(
                matches!(lift_open_lot(&with(key, value)), Lifted::Malformed),
                "{key}"
            );
        }
        for value in [json!(null), json!("0.00"), json!(0), json!("")] {
            assert!(matches!(
                lift_closed_lot(&with("wash_sale_adjustment", value)),
                Lifted::Legs { .. }
            ));
        }
        assert!(matches!(
            lift_closed_lot(&with("lot_note", json!("x"))),
            Lifted::Legs { .. }
        ));
    }

    #[test]
    fn a_gain_that_disagrees_with_proceeds_less_basis_is_malformed() {
        let mut row = closed();
        row["realized_gain"] = json!("-9.89");
        assert!(
            matches!(lift_closed_lot(&row), Lifted::Legs { .. }),
            "rounding"
        );
        row["realized_gain"] = json!("0.00");
        assert!(matches!(lift_closed_lot(&row), Lifted::Malformed));
        row.as_object_mut().unwrap().remove("realized_gain");
        assert!(
            matches!(lift_closed_lot(&row), Lifted::Legs { .. }),
            "no gain"
        );
    }

    #[test]
    fn a_row_missing_or_garbling_a_figure_is_malformed() {
        for (key, value) in [
            ("quantity", json!("0")),
            ("quantity", json!("abc")),
            ("cost_basis", json!("-1.00")),
            ("acquired", json!("03/02/2026")),
            ("closed", json!("2026-02-01")),
            ("proceeds", Value::Null),
            ("symbol", json!(" ")),
        ] {
            let mut row = closed();
            row[key] = value;
            assert!(
                matches!(lift_closed_lot(&row), Lifted::Malformed),
                "{key}: {}",
                row[key]
            );
        }
    }

    /// Invented lots in a joint account and a Roth IRA, through the reader
    /// and the realized engine: each sale books its own lot's basis, the
    /// unsold part of a purchase never washes its sale, an IRA purchase
    /// within 30 days disallows a loss for good, and another year's lot is
    /// that year's.
    #[test]
    fn the_lots_book_their_own_basis_and_wash_across_accounts() {
        let lot =
            |account: &str, kind: &str, symbol: &str, acquired: &str, qty: &str, cost: &str| {
                json!({ "account_id": account, "account_type": kind, "symbol": symbol,
                    "acquired": acquired, "quantity": qty, "cost_basis": cost })
            };
        let sold = |mut row: Value, closed: &str, proceeds: &str| {
            row["closed"] = closed.into();
            row["proceeds"] = proceeds.into();
            row
        };
        let (joint, ira) = ("ACCT-XXXX-0001", "ACCT-XXXX-0002");
        let closed = json!({ "schema": CLOSED_SCHEMA, "items": [
            // A loss of 100 on part of a purchase whose rest, held, was
            // bought 18 days before the sale: never its replacement.
            sold(lot(joint, "JOINT", "AAAA", "2026-03-02", "10", "1000.00"), "2026-03-20", "900.00"),
            // A gain of 20.
            sold(lot(joint, "JOINT", "BBBB", "2026-01-05", "1", "100.00"), "2026-02-10", "120.00"),
            // The newer of two lots sold: a loss of 10, where first in,
            // first out would book the older lot's gain of 30.
            sold(lot(joint, "JOINT", "CCCC", "2026-05-01", "1", "50.00"), "2026-07-01", "40.00"),
            // A loss of 15 the IRA's purchase 9 days later washes.
            sold(lot(joint, "JOINT", "EEEE", "2026-05-01", "3", "60.00"), "2026-06-01", "45.00"),
            // Another year's purchase and sale.
            sold(lot(joint, "JOINT", "DDDD", "2025-11-03", "1", "10.00"), "2025-12-01", "99.00"),
        ]});
        let open = json!({ "schema": OPEN_SCHEMA, "items": [
            lot(joint, "JOINT", "AAAA", "2026-03-02", "5", "500.00"),
            lot(joint, "JOINT", "CCCC", "2026-04-01", "1", "10.00"),
            lot(ira, "IRA_ROTH_NEW", "EEEE", "2026-06-10", "3", "30.00"),
        ]});
        let capture = super::super::assemble(
            "wfr",
            2026,
            "2026-12-30",
            &[(CLOSED_SCHEMA, closed), (OPEN_SCHEMA, open)],
            &[],
        );
        let pt = super::super::provider_trades(&capture).unwrap();
        assert_eq!(pt.malformed_rows, 0);
        assert_eq!(
            pt.trades.len(),
            10,
            "four sold lots' two legs, two open lots"
        );
        assert_eq!(pt.wash_only.len(), 1, "the IRA's purchase");
        assert_eq!(pt.sheltered_rows.get("ira_roth_new"), Some(&1));
        let ytd = realized::compute(&[pt], "2026-12-30");
        assert_eq!(ytd.unmatched_closes, 0);
        assert_eq!(
            ytd.wash_sales.disallowed_by_retirement,
            Amount::parse("15.00").unwrap()
        );
        assert_eq!(
            ytd.wash_sales.disallowed_total,
            Amount::parse("15.00").unwrap()
        );
        // −100 + 20 − 10 − 15, with the 15 disallowed.
        assert_eq!(ytd.short_term, Amount::parse("-90.00").unwrap());
        assert_eq!(ytd.long_term, Amount::ZERO);
        // The held rest of AAAA's purchase is named, not applied.
        let same = &ytd.wash_sales.same_purchase;
        assert_eq!(same.len(), 1);
        assert_eq!(
            (same[0].symbol.as_str(), same[0].acquired.as_str()),
            ("AAAA", "2026-03-02")
        );
        let warning = ytd
            .warnings
            .iter()
            .find(|w| w.code == "realized_same_purchase_lots")
            .unwrap();
        assert!(
            warning.message.contains("AAAA sold ") && warning.message.contains("wfr"),
            "{}",
            warning.message
        );

        // A capture naming no year cannot be scoped: both feeds unreadable.
        let mut yearless = capture.clone();
        yearless.as_object_mut().unwrap().remove("year");
        let pt = super::super::provider_trades(&yearless).unwrap();
        assert_eq!(pt.unscoped_feeds, [CLOSED_SCHEMA, OPEN_SCHEMA]);
        assert_eq!((pt.unreadable_sources, pt.unreadable_total()), (0, 2));
        assert!(pt.trades.is_empty());
        // Warned with the re-pull that writes the year, not as a schema
        // this build cannot read.
        let ytd = realized::compute(&[pt], "2026-12-30");
        let codes: Vec<&str> = ytd.warnings.iter().map(|w| w.code.as_str()).collect();
        assert!(codes.contains(&"realized_unscoped_capture"), "{codes:?}");
        assert!(!codes.contains(&"realized_unreadable_capture"), "{codes:?}");
        let unscoped = ytd
            .warnings
            .iter()
            .find(|w| w.code == "realized_unscoped_capture")
            .unwrap();
        assert!(
            unscoped.message.contains("--provider wfr"),
            "{}",
            unscoped.message
        );
        assert!(
            unscoped.message.contains(CLOSED_SCHEMA),
            "{}",
            unscoped.message
        );
    }

    /// Two lots of one day in 2025, of different basis, read as open by
    /// the 2025 capture; in 2026 one is sold whole and half of the other.
    /// Each sale finds its own lot through the earlier year's purchases:
    /// the whole sale by its key, the partial one by the basis it names.
    #[test]
    fn a_lot_bought_in_one_year_is_sold_from_that_years_capture() {
        use crate::estimate::realized::{
            HistoryGap, Holdings, LotHistory, NextYear, UnverifiedReason,
        };
        let row = |qty: &str, cost: &str| {
            json!({ "account_id": "ACCT-XXXX-0001", "account_type": "JOINT",
                    "symbol": "ZZZZ", "acquired": "2025-11-03", "quantity": qty,
                    "cost_basis": cost })
        };
        let sold = |mut r: Value, closed: &str, proceeds: &str| {
            r["closed"] = closed.into();
            r["proceeds"] = proceeds.into();
            r
        };
        let capture = |year: u16, closed: Vec<Value>, open: Vec<Value>| {
            super::super::assemble(
                "wfr",
                year,
                "2026-12-30",
                &[
                    (
                        CLOSED_SCHEMA,
                        json!({ "schema": CLOSED_SCHEMA, "items": closed }),
                    ),
                    (OPEN_SCHEMA, json!({ "schema": OPEN_SCHEMA, "items": open })),
                ],
                &[],
            )
        };
        // 2025: a 1-share lot at 150 listed first, a 2-share lot at 200.
        let y2025 = capture(2025, vec![], vec![row("1", "150.00"), row("2", "200.00")]);
        // 2026: the 150 lot sold whole for 120 (−30); one share of the 200
        // lot sold for 130 (130 − 100 = +30), the other still held.
        let y2026 = capture(
            2026,
            vec![
                sold(row("1", "150.00"), "2026-01-20", "120.00"),
                sold(row("1", "100.00"), "2026-02-10", "130.00"),
            ],
            vec![row("1", "100.00")],
        );
        let earlier = super::super::provider_trades(&y2025).unwrap();
        let mut pt = super::super::provider_trades(&y2026).unwrap();
        assert_eq!(
            pt.trades.len(),
            2,
            "only the 2026 sales: the purchases are 2025's"
        );
        pt.history = Some(LotHistory {
            year: 2026,
            earlier: earlier.trades,
            gap: HistoryGap {
                year: 2024,
                unreadable: false,
            },
            later: Vec::new(),
            next_year: NextYear::Missing,
            holdings: Holdings::Unverified(UnverifiedReason::NoCapture),
            feed_gaps: Vec::new(),
            earlier_wash_only: earlier.wash_only,
            later_wash_only: Vec::new(),
        });
        let ytd = realized::compute(&[pt], "2026-12-30");
        assert_eq!(ytd.unmatched_closes, 0);
        // −30 + 30; first in, first out or the day alone would sell the
        // 150 lot's share for the partial sale: −30 − 20.
        assert_eq!(ytd.short_term, Amount::ZERO);
        assert_eq!(ytd.open_cost_basis, Amount::parse("100.00").unwrap());
    }

    /// A first pull: a lot bought in 2025 and sold in 2026, with no 2025
    /// capture. The sale finds no lot; the estimate says so and names the
    /// pull that supplies the purchase, never inventing a basis.
    #[test]
    fn a_sale_whose_purchase_year_was_never_pulled_is_named() {
        use crate::estimate::realized::{
            HistoryGap, Holdings, LotHistory, NextYear, UnverifiedReason,
        };
        let row = json!({ "account_id": "ACCT-XXXX-0001", "account_type": "JOINT",
            "symbol": "ZZZZ", "acquired": "2025-11-03", "closed": "2026-01-20",
            "quantity": "1", "cost_basis": "150.00", "proceeds": "120.00" });
        let capture = super::super::assemble(
            "wfr",
            2026,
            "2026-12-30",
            &[
                (
                    CLOSED_SCHEMA,
                    json!({ "schema": CLOSED_SCHEMA, "items": [row] }),
                ),
                (OPEN_SCHEMA, json!({ "schema": OPEN_SCHEMA, "items": [] })),
            ],
            &[],
        );
        let mut pt = super::super::provider_trades(&capture).unwrap();
        assert_eq!(pt.trades.len(), 1, "the sale only: its purchase is 2025's");
        pt.history = Some(LotHistory {
            year: 2026,
            earlier: Vec::new(),
            gap: HistoryGap {
                year: 2025,
                unreadable: false,
            },
            later: Vec::new(),
            next_year: NextYear::Missing,
            holdings: Holdings::Unverified(UnverifiedReason::NoCapture),
            feed_gaps: Vec::new(),
            earlier_wash_only: Vec::new(),
            later_wash_only: Vec::new(),
        });
        let ytd = realized::compute(&[pt], "2026-12-30");
        assert_eq!(ytd.unmatched_closes, 1);
        assert_eq!(ytd.short_term, Amount::ZERO, "no basis is invented");
        let missing = ytd
            .warnings
            .iter()
            .find(|w| w.code == "realized_missing_history")
            .expect("the missing year is named");
        assert!(
            missing.message.contains("--year 2025") && missing.message.contains("wfr"),
            "{}",
            missing.message
        );
    }

    /// A collector that reads the exports once per month and folds the
    /// answers repeats every lot: the feed is left out and named, never
    /// counted several times. A single read records a window per month too
    /// and reads as usual.
    #[test]
    fn a_feed_read_once_per_window_is_left_out() {
        use super::super::WindowSpan;
        let months = ["01", "02", "03", "04"];
        let windows: Vec<WindowSpan> = months
            .iter()
            .map(|m| WindowSpan {
                since: format!("2026-{m}-01"),
                until: format!("2026-{m}-28"),
                fetched: "2026-04-30".into(),
                warnings: Vec::new(),
            })
            .collect();
        let mut sold = closed();
        sold["closed"] = json!("2026-03-20");
        let capture = |copies: usize| {
            super::super::assemble(
                "wfr",
                2026,
                "2026-04-30",
                &[
                    (
                        CLOSED_SCHEMA,
                        json!({ "schema": CLOSED_SCHEMA,
                        "items": vec![sold.clone(); copies] }),
                    ),
                    (OPEN_SCHEMA, json!({ "schema": OPEN_SCHEMA, "items": [] })),
                ],
                &windows,
            )
        };
        let once = super::super::provider_trades(&capture(1)).unwrap();
        assert!(once.repeated_feeds.is_empty());
        assert_eq!(once.trades.len(), 2);

        // Three reads of four folded (one month's read left out) repeat
        // every lot too.
        let partial = super::super::provider_trades(&capture(3)).unwrap();
        assert_eq!(partial.repeated_feeds, [CLOSED_SCHEMA]);
        assert!(partial.trades.is_empty());

        // Four reads whose valuations moved between them repeat every lot
        // too: the key ignores `market_value`.
        let mut moved = capture(4);
        let items = moved["sources"][CLOSED_SCHEMA]["items"]
            .as_array_mut()
            .unwrap();
        for (n, row) in items.iter_mut().enumerate() {
            row["market_value"] = json!(format!("{}.00", 90 + n));
        }
        let moved = super::super::provider_trades(&moved).unwrap();
        assert_eq!(moved.repeated_feeds, [CLOSED_SCHEMA]);

        let folded = super::super::provider_trades(&capture(4)).unwrap();
        assert_eq!(folded.repeated_feeds, [CLOSED_SCHEMA]);
        assert!(folded.trades.is_empty());
        assert_eq!(folded.unreadable_total(), 1);
        let ytd = realized::compute(&[folded], "2026-04-30");
        assert!(ytd
            .warnings
            .iter()
            .any(|w| w.code == "realized_repeated_feed"));
        assert_eq!(ytd.short_term, Amount::ZERO);
    }

    /// A single read holding a pair of identical lots beside a third lot
    /// is read as it stands.
    #[test]
    fn a_pair_of_identical_lots_in_one_read_is_read() {
        let windows: Vec<super::super::WindowSpan> = ["01", "02", "03"]
            .iter()
            .map(|m| super::super::WindowSpan {
                since: format!("2026-{m}-01"),
                until: format!("2026-{m}-28"),
                fetched: "2026-03-30".into(),
                warnings: Vec::new(),
            })
            .collect();
        let mut a = closed();
        a["closed"] = json!("2026-03-20");
        let mut b = a.clone();
        b["symbol"] = json!("bbbb");
        let capture = super::super::assemble(
            "wfr",
            2026,
            "2026-03-30",
            &[
                (
                    CLOSED_SCHEMA,
                    json!({ "schema": CLOSED_SCHEMA, "items": [a.clone(), a, b] }),
                ),
                (OPEN_SCHEMA, json!({ "schema": OPEN_SCHEMA, "items": [] })),
            ],
            &windows,
        );
        let pt = super::super::provider_trades(&capture).unwrap();
        assert!(pt.repeated_feeds.is_empty());
        assert_eq!(pt.trades.len(), 6);
    }

    /// One lot listed twice in a single read of three months is read: two
    /// copies are short of the three a fold of three reads leaves.
    #[test]
    fn one_lot_listed_twice_in_a_single_read_is_read() {
        let windows: Vec<super::super::WindowSpan> = ["01", "02", "03"]
            .iter()
            .map(|m| super::super::WindowSpan {
                since: format!("2026-{m}-01"),
                until: format!("2026-{m}-28"),
                fetched: "2026-03-30".into(),
                warnings: Vec::new(),
            })
            .collect();
        let mut a = closed();
        a["closed"] = json!("2026-03-20");
        let capture = super::super::assemble(
            "wfr",
            2026,
            "2026-03-30",
            &[
                (
                    CLOSED_SCHEMA,
                    json!({ "schema": CLOSED_SCHEMA, "items": [a.clone(), a] }),
                ),
                (OPEN_SCHEMA, json!({ "schema": OPEN_SCHEMA, "items": [] })),
            ],
            &windows,
        );
        let pt = super::super::provider_trades(&capture).unwrap();
        assert!(pt.repeated_feeds.is_empty());
        assert_eq!(pt.trades.len(), 4);
    }
}
