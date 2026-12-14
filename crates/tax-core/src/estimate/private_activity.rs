//! The AMT preference for **private activity bond interest** — the pure
//! judgment behind the `private_activity_bond_interest` fill.
//!
//! Interest on a specified private activity bond is exempt from the regular
//! tax and is an AMT preference item (IRC § 57(a)(5)(A); Form 6251 line 2g).
//! A fund's exempt-interest dividends carry the preference in the share the
//! fund earned on such bonds (§ 57(a)(5)(B)), which the fund reports in
//! 1099-DIV box 13, and a bond held directly reports it in 1099-INT box 9.
//! No brokerage feed names that share, so this module applies the fund
//! catalog's published share ([`super::fund_catalog::PRIVATE_ACTIVITY`]) to
//! each fund's tax-exempt interest. Bonds issued in 2009 and 2010 are not
//! specified private activity bonds (§ 57(a)(5)(C)(vi)); the issuers' shares
//! already leave them out.
//!
//! A fund the catalog lists no share for has an UNKNOWN share, not a zero
//! one, and so does tax-exempt interest no symbol paid (a bond held
//! directly). Neither is counted, and both are named with their amounts, so
//! the AMT output can say which funds it could not price and how far AMTI
//! could be understated.

use super::amount::{Amount, Rate};
use super::fund_catalog::PrivateActivityShare;
use super::investment_income::IncomeRow;

/// One symbol's tax-exempt interest and the preference its share makes of
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FundPreference {
    pub symbol: String,
    /// The year's tax-exempt interest the symbol paid (box 12).
    pub tax_exempt_interest: Amount,
    /// The published share of it earned on private activity bonds; `None`
    /// when the catalog holds none.
    pub share: Option<Rate>,
    /// `share × tax_exempt_interest`; `None` with an unknown share.
    pub preference: Option<Amount>,
    /// The issuer document the share was read from.
    pub source: Option<&'static str>,
}

/// The household's private activity bond interest as far as the catalog
/// can price it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivateActivity {
    /// The preference the known shares make — the fill's figure.
    pub preference: Amount,
    /// Every symbol that paid tax-exempt interest, largest first.
    pub funds: Vec<FundPreference>,
    /// Tax-exempt interest no symbol paid, per provider: a bond held
    /// directly, whose 1099-INT box 9 states its private activity part.
    pub unattributed: Vec<(String, Amount)>,
}

impl PrivateActivity {
    /// The symbols paying tax-exempt interest whose share is unknown.
    pub fn unknown_funds(&self) -> impl Iterator<Item = &FundPreference> {
        self.funds.iter().filter(|f| f.share.is_none())
    }

    /// The tax-exempt interest of unknown share: the unknown funds' and the
    /// unattributed. AMTI is understated by at most this much.
    pub fn unknown(&self) -> Amount {
        self.unknown_funds()
            .map(|f| f.tax_exempt_interest)
            .chain(self.unattributed.iter().map(|(_, a)| *a))
            .sum()
    }

    /// The names the unknown part is reported under: each unknown fund with
    /// its interest, and each provider's interest with no symbol.
    pub fn unknown_named(&self) -> Vec<String> {
        self.unknown_funds()
            .map(|f| format!("{} ({})", f.symbol, f.tax_exempt_interest.money()))
            .chain(self.unattributed.iter().map(|(provider, amount)| {
                format!("interest with no symbol at {provider} ({})", amount.money())
            }))
            .collect()
    }

    /// The engine-owned sentences every surface quotes.
    pub fn notes(&self) -> Vec<String> {
        let mut notes = Vec::new();
        let known: Vec<String> = self
            .funds
            .iter()
            .filter_map(|f| {
                let share = f.share?;
                Some(format!("{} {}", f.symbol, super::amount::percent(share)))
            })
            .collect();
        if !known.is_empty() {
            notes.push(format!(
                "{} of the tax-exempt interest is private activity bond interest, an AMT \
                 preference (§ 57(a)(5); Form 6251 line 2g): each fund's published share of \
                 its exempt-interest dividends ({}), from the fund catalog",
                self.preference.money(),
                known.join(", ")
            ));
        }
        let unknown = self.unknown();
        if unknown.is_positive() {
            notes.push(format!(
                "{} of tax-exempt interest has no published private-activity share in the \
                 fund catalog: {}. The share is unknown, not zero, and none of it is counted, \
                 so AMTI is understated by up to {}. The 1099-DIV's box 13 (1099-INT box 9) \
                 states it; `tax note figure private_activity_bond_interest` records it",
                unknown.money(),
                self.unknown_named().join(", "),
                unknown.money()
            ));
        }
        notes
    }
}

/// The JSON every surface reports it under: the known preference, each
/// fund's interest, share (null when unknown) and source, the symbol-less
/// interest, and the unknown total.
pub fn value(p: &PrivateActivity) -> serde_json::Value {
    serde_json::json!({
        "preference": p.preference.money(),
        "funds": p.funds.iter().map(|f| serde_json::json!({
            "symbol": f.symbol,
            "tax_exempt_interest": f.tax_exempt_interest.money(),
            "share": f.share.map(|s| s.to_string()),
            "preference": f.preference.map(Amount::money),
            "source": f.source,
        })).collect::<Vec<_>>(),
        "unattributed": p.unattributed.iter().map(|(provider, amount)| serde_json::json!({
            "provider": provider,
            "tax_exempt_interest": amount.money(),
        })).collect::<Vec<_>>(),
        "unknown": p.unknown().money(),
        "unknown_named": p.unknown_named(),
    })
}

/// Price the tax-exempt rows' private activity part. `rows` are the rows
/// the summation counted in `tax_exempt_interest`
/// ([`super::investment_income::InvestmentIncome::tax_exempt_rows`]: the
/// account policy already applied); each symbol's year total is multiplied
/// by its share once, so rounding happens once per fund.
pub fn from_rows(rows: &[IncomeRow], table: &[PrivateActivityShare]) -> PrivateActivity {
    let mut by_symbol: Vec<(String, Amount)> = Vec::new();
    let mut unattributed: Vec<(String, Amount)> = Vec::new();
    for row in rows {
        let (key, rollup) = match row.symbol.as_deref().filter(|s| !s.is_empty()) {
            Some(symbol) => (symbol, &mut by_symbol),
            None => (row.provider.as_str(), &mut unattributed),
        };
        match rollup.iter_mut().find(|(k, _)| k == key) {
            Some((_, total)) => *total += row.amount,
            None => rollup.push((key.to_string(), row.amount)),
        }
    }
    by_symbol.retain(|(_, a)| !a.is_zero());
    unattributed.retain(|(_, a)| !a.is_zero());
    let largest_first =
        |a: &(String, Amount), b: &(String, Amount)| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0));
    by_symbol.sort_by(largest_first);
    unattributed.sort_by(largest_first);

    let funds: Vec<FundPreference> = by_symbol
        .into_iter()
        .map(|(symbol, exempt)| {
            let entry = table.iter().find(|p| p.symbol == symbol);
            let share = entry.map(|p| Rate::from_millionths(p.share));
            FundPreference {
                preference: share.map(|s| s.apply(exempt)),
                share,
                source: entry.map(|p| p.source),
                tax_exempt_interest: exempt,
                symbol,
            }
        })
        .collect();
    let preference = funds.iter().filter_map(|f| f.preference).sum();
    PrivateActivity {
        preference,
        funds,
        unattributed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimate::account_tax::AccountTax;
    use crate::estimate::investment_income::IncomeKind;

    fn exempt(symbol: Option<&str>, provider: &str, cents: i64) -> IncomeRow {
        IncomeRow {
            provider: provider.into(),
            date: "2026-06-01".into(),
            symbol: symbol.map(str::to_string),
            kind: IncomeKind::TaxExemptInterest,
            amount: Amount::from_cents(cents),
            withholding: Amount::ZERO,
            account: AccountTax::Household,
        }
    }

    const TABLE: &[PrivateActivityShare] = &[
        PrivateActivityShare {
            symbol: "EXMUX",
            share: 125_000, // 12.50%
            as_of: "2025-12-31",
            source: "https://example.com/amt",
        },
        PrivateActivityShare {
            symbol: "ZEROX",
            share: 0,
            as_of: "2025-12-31",
            source: "https://example.com/amt",
        },
    ];

    /// A known share makes its preference; a zero share is a known zero;
    /// an unlisted fund and symbol-less interest are unknown, counted in
    /// nothing and named with their amounts.
    #[test]
    fn known_shares_price_and_unknown_ones_are_named() {
        let rows = [
            exempt(Some("EXMUX"), "fid", 40_000),
            exempt(Some("EXMUX"), "fid", 40_000),
            exempt(Some("ZEROX"), "schw", 10_000),
            exempt(Some("HIYLD"), "fid", 20_000),
            exempt(None, "etrd", 5_000),
        ];
        let p = from_rows(&rows, TABLE);
        // 12.5% × 800.00 = 100.00; ZEROX adds 0.
        assert_eq!(p.preference, Amount::from_cents(10_000));
        let symbols: Vec<&str> = p.funds.iter().map(|f| f.symbol.as_str()).collect();
        assert_eq!(symbols, ["EXMUX", "HIYLD", "ZEROX"]);
        assert_eq!(p.funds[2].preference, Some(Amount::ZERO));
        assert_eq!(p.funds[1].share, None);
        assert_eq!(p.unknown(), Amount::from_cents(25_000));
        assert_eq!(
            p.unknown_named(),
            [
                "HIYLD ($200.00)",
                "interest with no symbol at etrd ($50.00)"
            ]
        );
        let notes = p.notes().join("\n");
        for says in [
            "$100.00 of the tax-exempt interest is private activity bond interest",
            "EXMUX 12.5%",
            "ZEROX 0%",
            "$250.00 of tax-exempt interest has no published private-activity share",
            "unknown, not zero",
            "understated by up to $250.00",
            "box 13",
        ] {
            assert!(notes.contains(says), "{says}: {notes}");
        }
    }

    #[test]
    fn no_exempt_interest_says_nothing() {
        let p = from_rows(&[], TABLE);
        assert_eq!(p.preference, Amount::ZERO);
        assert!(p.funds.is_empty() && p.unattributed.is_empty());
        assert!(p.notes().is_empty());
    }
}
