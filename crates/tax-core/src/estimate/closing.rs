//! A rental sale's **closing-statement prorations**: the property tax
//! apportioned under § 164(d), the closing month's rent, and the tenant
//! deposits — what each does to the seller's Schedule E, cash at close and
//! amount realized.
//!
//! **The property tax.** In the year of a sale, the tax "properly allocable
//! to that part of such year which ends on the day before the date of the
//! sale" is treated as imposed on the seller and the rest on the buyer
//! (§ 164(d)(1); Reg. § 1.164-6(b)(1)(i)), whether or not the parties
//! apportion it and whoever pays the bill; each deducts only its own share
//! (Reg. § 1.164-6(a)). The sale day is the buyer's: Reg. § 1.164-6(b)(3)
//! Example 1 gives the seller of a June 30 sale 90/365 of an April-to-March
//! tax year. The real property tax year is the one the law imposing the tax
//! names (Reg. § 1.164-6(c)); this module takes the calendar year.
//!
//! - A bill the seller paid before the close (the escrow disbursed it): the
//!   seller deducts its share only, and the buyer reimburses the rest at the
//!   close. The reimbursement is not part of the amount realized
//!   (§ 1001(b)(1); Reg. § 1.1001-1(b)(1)) — and with none, the price is
//!   deemed to include it (Example 1 there: $49,250 realized on a $50,000
//!   price).
//! - A bill payable after the close: the buyer pays it. The seller still
//!   deducts its share in the year of sale (a cash-method seller is treated
//!   as having paid it: § 164(d)(2)(A); Reg. § 1.164-6(d)(1), which also
//!   covers a seller liable for a tax not payable until after the sale), and
//!   that share is part of the amount realized as a tax of the seller's the
//!   buyer pays (§ 1001(b)(2); Reg. § 1.1001-1(b)(2), Example 2). The closing
//!   credit to the buyer for it offsets it.
//!
//! **Rent.** Rent the seller collected for the days from the close on is the
//! buyer's; the seller credits it at the close, in the same year, so it
//! reduces the seller's rents rather than the price.
//!
//! **Deposits.** A tenant's security deposit is not income while it is held
//! to be returned (Pub. 527, "Security deposits"; the Schedule E assembler
//! excludes it). Handed to the buyer, it reduces the cash at close and not
//! the amount realized: the buyer takes over the seller's duty to return
//! it, a liability the amount realized includes (Reg. § 1.1001-2(a)(1)),
//! which offsets the credit.
//!
//! The rental projection computes the shares from the ledgers
//! ([`TaxApportionment`], [`RentProration`], gathered in [`Computed`]) and
//! puts the seller's property tax and rent on the worksheet. [`settle`]
//! turns them and the scenario's `closing_statement` into the sale's cash
//! at close and its § 1001 amount realized. Pure.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

use super::amortization::Ymd;
use super::amount::Amount;
use super::scenario::RentalSale;
use crate::core::time::{days_in_month, days_in_year};

/// How one property-tax bill of the sale year stood at the close.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BillStatus {
    /// Disbursed on or before the close: the ledger shows it, or the
    /// projection dates it there. The seller paid the whole bill.
    Paid,
    /// Disbursed after the close, in the year: the buyer pays the bill.
    Due,
    /// Not placed either side of the close: a prior-year figure with no
    /// date (the Form 1098 box 10, the prior worksheet), or a bill expected
    /// between a stale capture and the close that nothing shows paid. Which
    /// side pays it is not known.
    Unknown,
}

impl BillStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            BillStatus::Paid => "paid",
            BillStatus::Due => "due",
            BillStatus::Unknown => "unknown",
        }
    }
}

/// One bill of the sale year's property tax, as the projection read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bill {
    /// What the bill is and where it was read, for the basis.
    pub label: String,
    pub date: Option<Ymd>,
    pub amount: Amount,
    pub status: BillStatus,
    /// The projection's `source` name for where the figure came from.
    pub source: Cow<'static, str>,
}

/// A bill split at the close.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitBill {
    pub bill: Bill,
    /// The part of the year before the close day: the seller's deduction.
    pub seller_share: Amount,
    /// The rest: the buyer's.
    pub buyer_share: Amount,
}

/// The § 164(d) apportionment of the sale year's property tax for one
/// property.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaxApportionment {
    pub close: Ymd,
    /// January 1 through the day before the close.
    pub seller_days: i64,
    pub year_days: i64,
    pub bills: Vec<SplitBill>,
}

impl TaxApportionment {
    /// Split each bill by the days of the calendar year before the close.
    pub fn new(close: Ymd, bills: Vec<Bill>) -> Self {
        let jan_1 = Ymd {
            year: close.year,
            month: 1,
            day: 1,
        };
        let seller_days = close.days() - jan_1.days();
        let year_days = i64::from(days_in_year(close.year));
        let bills = bills
            .into_iter()
            .map(|bill| {
                let seller_share = bill.amount.scaled(seller_days, year_days);
                SplitBill {
                    buyer_share: bill.amount - seller_share,
                    seller_share,
                    bill,
                }
            })
            .collect();
        TaxApportionment {
            close,
            seller_days,
            year_days,
            bills,
        }
    }

    fn sum(&self, status: Option<BillStatus>, f: impl Fn(&SplitBill) -> Amount) -> Amount {
        self.bills
            .iter()
            .filter(|b| status.is_none_or(|s| b.bill.status == s))
            .map(f)
            .sum()
    }

    /// The year's bills.
    pub fn total(&self) -> Amount {
        self.sum(None, |b| b.bill.amount)
    }

    /// The seller's deduction: its share of every bill.
    pub fn seller_share(&self) -> Amount {
        self.sum(None, |b| b.seller_share)
    }

    pub fn seller_share_of(&self, status: BillStatus) -> Amount {
        self.sum(Some(status), |b| b.seller_share)
    }

    pub fn buyer_share_of(&self, status: BillStatus) -> Amount {
        self.sum(Some(status), |b| b.buyer_share)
    }

    pub fn amount_of(&self, status: BillStatus) -> Amount {
        self.sum(Some(status), |b| b.bill.amount)
    }

    /// The bills already on the worksheet: the paid ones, from the ledger
    /// or the projection.
    pub fn on_worksheet(&self) -> Amount {
        self.amount_of(BillStatus::Paid)
    }

    /// What the worksheet's `property_tax` line takes so that it carries the
    /// seller's share and no more: less the buyer's share of each paid bill,
    /// plus the seller's share of each bill paid after the close or not placed.
    pub fn adjustment(&self) -> Amount {
        self.seller_share() - self.on_worksheet()
    }

    /// The seller's days as a range, ` (January 1 to <the day before the
    /// close>)`; `None` for a January 1 close, which leaves the seller none.
    fn seller_span(&self) -> Option<String> {
        if self.seller_days <= 0 {
            return None;
        }
        crate::core::time::iso_from_days(self.close.days() - 1)
            .map(|last| format!(" (January 1 to {last})"))
    }

    /// The apportionment in words: the fraction, each bill's split, and
    /// what follows for the deduction.
    pub fn basis(&self) -> String {
        let bills = self
            .bills
            .iter()
            .map(|b| {
                format!(
                    "{} {} — seller {}, buyer {}",
                    b.bill.label,
                    b.bill.amount.money(),
                    b.seller_share.money(),
                    b.buyer_share.money()
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        let mut parts = vec![format!(
            "the seller's share of the {} property tax is the part of the year before the {} \
             close — {} of {} days{}, {} of the {} billed (§ 164(d)(1); Reg. § 1.164-6(b)(1)(i), \
             the calendar year taken as the real property tax year): {bills}",
            self.close.year,
            self.close.iso(),
            self.seller_days,
            self.year_days,
            self.seller_span().unwrap_or_default(),
            self.seller_share().money(),
            self.total().money()
        )];
        if !self.amount_of(BillStatus::Paid).is_zero() {
            parts.push(format!(
                "the {} disbursed by the close is on the worksheet in full, so the buyer's {} \
                 comes off — the buyer reimburses it at the close",
                self.amount_of(BillStatus::Paid).money(),
                self.buyer_share_of(BillStatus::Paid).money()
            ));
        }
        if !self.amount_of(BillStatus::Due).is_zero() {
            parts.push(format!(
                "the {} payable after the close is the buyer's to pay, and the seller's {} of it \
                 is deducted as paid in the year of sale (§ 164(d)(2)(A); Reg. § 1.164-6(d)(1)) \
                 and credited to the buyer at the close",
                self.amount_of(BillStatus::Due).money(),
                self.seller_share_of(BillStatus::Due).money()
            ));
        }
        if !self.amount_of(BillStatus::Unknown).is_zero() {
            parts.push(format!(
                "nothing places the {} bill either side of the close, so the seller's {} of it \
                 is deducted and who pays it is left to the settlement statement",
                self.amount_of(BillStatus::Unknown).money(),
                self.seller_share_of(BillStatus::Unknown).money()
            ));
        }
        parts.join("; ")
    }
}

/// The closing month's rent, prorated for the buyer's days.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RentProration {
    pub close: Ymd,
    /// Rent received or projected for the closing month.
    pub month_rent: Amount,
    /// The close day through the month's last day: the buyer's.
    pub buyer_days: i64,
    pub month_days: i64,
    /// `month_rent × buyer_days / month_days`.
    pub computed: Amount,
    /// The settlement statement's `rent_credit_to_buyer`, which wins.
    pub stated: Option<Amount>,
}

impl RentProration {
    /// `None` when no rent came in or is projected for the closing month:
    /// with none of that month's rent on the worksheet, no credit comes off
    /// it — not even a stated one, which still lowers the cash at close.
    pub fn new(close: Ymd, month_rent: Amount, stated: Option<Amount>) -> Option<Self> {
        if month_rent.is_zero() {
            return None;
        }
        let month_days = i64::from(days_in_month(close.year, close.month));
        let buyer_days = month_days - i64::from(close.day) + 1;
        Some(RentProration {
            close,
            month_rent,
            buyer_days,
            month_days,
            computed: month_rent.scaled(buyer_days, month_days),
            stated,
        })
    }

    /// The credit to the buyer: the statement's figure, else the computed.
    pub fn credit(&self) -> Amount {
        self.stated.unwrap_or(self.computed)
    }

    pub fn basis(&self) -> String {
        let computed = format!(
            "{} of the closing month's {} rent — {} of {} days ({} to the month's end), the \
             buyer's from the close day",
            self.computed.money(),
            self.month_rent.money(),
            self.buyer_days,
            self.month_days,
            self.close.iso()
        );
        let tail = "credited to the buyer at the close, so it comes off the seller's rents: rent \
                    for the days the buyer owns the property is the buyer's";
        match self.stated {
            Some(s) => format!(
                "{} — the settlement statement's rent_credit_to_buyer (computed: {computed}), \
                 {tail}",
                s.money()
            ),
            None => format!("{computed}, {tail}"),
        }
    }
}

/// One property's closing prorations, as the projection computed them.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PropertyClosing {
    pub property: String,
    pub tax: Option<TaxApportionment>,
    pub rent: Option<RentProration>,
    /// The rent credit came off this property's worksheet: the landing put
    /// it on every stored worksheet it targets, holding none. Set by
    /// `rental_projection::land`, which alone knows; `false` before that.
    pub rent_on_worksheet: bool,
}

impl PropertyClosing {
    /// The settlement statement's rent credit came off this worksheet.
    fn stated_rent_on_worksheet(&self) -> bool {
        self.rent_on_worksheet && self.rent.as_ref().is_some_and(|r| r.stated.is_some())
    }
}

/// What the rental projection computed for the sale's closing statement,
/// across the properties that close with it. `rental_projection::land`
/// carries it on the projected copy's `rental_sale`
/// (`RentalSale::computed_closing`), from which the engine passes it to
/// [`settle`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Computed {
    pub close: Ymd,
    pub properties: Vec<PropertyClosing>,
}

impl Computed {
    fn taxes(&self) -> impl Iterator<Item = &TaxApportionment> {
        self.properties.iter().filter_map(|p| p.tax.as_ref())
    }

    fn tax_sum(&self, f: impl Fn(&TaxApportionment) -> Amount) -> Amount {
        self.taxes().map(f).sum()
    }

    fn rents(&self) -> impl Iterator<Item = &RentProration> {
        self.properties.iter().filter_map(|p| p.rent.as_ref())
    }
}

/// Where a closing figure came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// `rental_sale.closing_statement`.
    Statement,
    /// The rental projection, from the ledgers.
    Computed,
    /// Neither: counted as zero, and the basis says what would set it.
    NotKnown,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::Statement => "settlement_statement",
            Origin::Computed => "computed",
            Origin::NotKnown => "not_known",
        }
    }
}

/// One closing credit with its origin and basis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credit {
    pub amount: Amount,
    pub origin: Origin,
    pub basis: String,
}

/// The sale's closing prorations settled: the credits, what they do to the
/// cash at close, and the § 1001 amount realized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settlement {
    /// `sale_price − selling_costs`.
    pub contract: Amount,
    pub property_tax_credit_to_seller: Credit,
    pub property_tax_credit_to_buyer: Credit,
    pub rent_credit_to_buyer: Credit,
    pub deposits_transferred: Credit,
    /// The buyer's share of the property tax the seller paid — excluded
    /// from the amount realized (§ 1001(b)(1)).
    pub buyer_share_seller_paid: Amount,
    /// The seller's share of the property tax the buyer pays — included in
    /// the amount realized (§ 1001(b)(2)).
    pub seller_share_buyer_pays: Amount,
    /// `(credit to seller − buyer_share_seller_paid) + (seller_share_buyer_pays
    /// − credit to buyer)`: zero when the credits are the § 164(d) shares.
    pub amount_realized_adjustment: Amount,
    pub amount_realized_basis: String,
    /// What the credits add to the cash at close: the reimbursement in, the
    /// credits to the buyer and the deposits out.
    pub cash_adjustment: Amount,
    pub notes: Vec<String>,
}

impl Settlement {
    /// The amount realized: the contract price net of selling costs, with
    /// the § 1001(b) property-tax adjustment.
    pub fn amount_realized(&self) -> Amount {
        self.contract + self.amount_realized_adjustment
    }

    /// The engine's one-paragraph account of the settlement.
    pub fn summary(&self) -> String {
        let credit = |label: &str, c: &Credit| {
            format!("{label} {} ({})", c.amount.money(), c.origin.as_str())
        };
        let mut parts = vec![
            format!(
                "the closing statement's prorations move the cash at close by {}: {}, {}, {}, {}",
                signed_money(self.cash_adjustment),
                credit(
                    "property tax credited to the seller",
                    &self.property_tax_credit_to_seller
                ),
                credit(
                    "property tax credited to the buyer",
                    &self.property_tax_credit_to_buyer
                ),
                credit("rent credited to the buyer", &self.rent_credit_to_buyer),
                credit("deposits handed over", &self.deposits_transferred),
            ),
            self.amount_realized_basis.clone(),
        ];
        parts.extend(self.notes.iter().cloned());
        parts.join("; ")
    }
}

/// A signed amount for prose: `−$1234.56` rather than `$-1234.56`.
pub fn signed_money(a: Amount) -> String {
    if a.is_negative() {
        format!("−{}", (-a).money())
    } else {
        a.money().to_string()
    }
}

/// Settle the sale's closing prorations from the scenario's
/// `closing_statement` and `computed`, what the rental projection computed
/// at the close (`None` when it did not run: off, no ledgers, nothing to
/// project to). `None` when there is neither: nothing to settle, and the
/// amount realized is the contract price net of selling costs.
///
/// The property tax: with no statement figure, the credits are the computed
/// § 164(d) shares — the buyer's share of the bills the seller paid comes
/// back to the seller, the seller's share of the bills the buyer pays goes
/// to the buyer — and the amount realized is unchanged. A statement figure
/// for either credit decides both (the one left out is zero) and says which
/// side paid: a credit to the seller only means the seller paid the year's
/// bills, a credit to the buyer only means the buyer pays them. The amount
/// realized then moves by what the statement's credits differ from the
/// § 164(d) shares (Reg. § 1.1001-1(b)). With no computed shares (the
/// projection off, or nothing sized the tax), the statement's credits are
/// taken as the shares.
pub fn settle(sale: &RentalSale, computed: Option<&Computed>) -> Option<Settlement> {
    let statement = sale.closing_statement.clone().unwrap_or_default();
    if sale.closing_statement.is_none() && computed.is_none() {
        return None;
    }
    let contract = sale.sale_price - sale.selling_costs;
    let mut notes: Vec<String> = Vec::new();
    let stated_field = |field: &str| format!("the settlement statement's {field}");

    // ---- the property tax.
    let apportioned = computed.is_some_and(|c| c.taxes().next().is_some());
    let shares = |status: BillStatus, seller: bool| {
        computed.map_or(Amount::ZERO, |c| {
            c.tax_sum(|t| {
                if seller {
                    t.seller_share_of(status)
                } else {
                    t.buyer_share_of(status)
                }
            })
        })
    };
    let (paid_buyer, due_seller) = (
        shares(BillStatus::Paid, false),
        shares(BillStatus::Due, true),
    );
    let all_buyer =
        paid_buyer + shares(BillStatus::Due, false) + shares(BillStatus::Unknown, false);
    let all_seller =
        due_seller + shares(BillStatus::Paid, true) + shares(BillStatus::Unknown, true);
    let unknown = computed.map_or(Amount::ZERO, |c| {
        c.tax_sum(|t| t.amount_of(BillStatus::Unknown))
    });
    let (to_seller, to_buyer, excluded, included) = match (
        statement.property_tax_credit_to_seller,
        statement.property_tax_credit_to_buyer,
    ) {
        (None, None) => {
            if unknown.is_positive() {
                notes.push(format!(
                    "nothing places the {} property tax bill either side of the close, so \
                     whether the seller paid it before the close (the buyer reimburses its share) \
                     or the buyer pays it (the seller credits its share) is not known, and no \
                     credit for it is counted — \
                     rental_sale.closing_statement.property_tax_credit_to_seller or \
                     .property_tax_credit_to_buyer from the settlement statement settles it",
                    unknown.money()
                ));
            }
            // Apportioned bills settle both credits, a zero one included:
            // "none of the year's bills is on that side" is computed too.
            let origin = if apportioned {
                Origin::Computed
            } else {
                Origin::NotKnown
            };
            let to_seller = Credit {
                amount: paid_buyer,
                origin,
                basis: if !apportioned {
                    "no property tax is apportioned, so nothing is reimbursed".into()
                } else if paid_buyer.is_zero() {
                    "none: no bill of the year left escrow by the close".into()
                } else {
                    format!(
                        "the buyer's share of the property tax the seller paid before the close, \
                         {} (§ 164(d)(1)(B)), reimbursed at the close; not part of the amount \
                         realized (§ 1001(b)(1); Reg. § 1.1001-1(b)(1))",
                        paid_buyer.money()
                    )
                },
            };
            let to_buyer = Credit {
                amount: due_seller,
                origin,
                basis: if !apportioned {
                    "no property tax is apportioned, so nothing is credited".into()
                } else if due_seller.is_zero() {
                    "none: no bill of the year is paid after the close".into()
                } else {
                    format!(
                        "the seller's share of the property tax the buyer pays after the close, \
                         {} (§ 164(d)(1)(A)), credited to the buyer; the amount realized \
                         includes it as a tax of the seller's the buyer pays (§ 1001(b)(2); Reg. \
                         § 1.1001-1(b)(2)), which the credit offsets",
                        due_seller.money()
                    )
                },
            };
            (to_seller, to_buyer, paid_buyer, due_seller)
        }
        (seller, buyer) => {
            let (cs, cb) = (
                seller.unwrap_or(Amount::ZERO),
                buyer.unwrap_or(Amount::ZERO),
            );
            let (excluded, included) = if !apportioned {
                notes.push(
                    "the projection apportioned no property tax (it is off, or nothing sized the \
                     year's bill), so the statement's property-tax credits are taken as the \
                     § 164(d) shares and the amount realized is not adjusted for them"
                        .into(),
                );
                (cs, cb)
            } else if cs.is_positive() && cb.is_zero() {
                if due_seller.is_positive() || unknown.is_positive() {
                    notes.push(
                        "the settlement statement credits the seller for property tax and not \
                         the buyer, so the year's bills are taken as paid by the seller before \
                         the close"
                            .into(),
                    );
                }
                (all_buyer, Amount::ZERO)
            } else if cb.is_positive() && cs.is_zero() {
                if paid_buyer.is_positive() || unknown.is_positive() {
                    notes.push(
                        "the settlement statement credits the buyer for property tax and not \
                         the seller, so the year's bills are taken as paid by the buyer after \
                         the close"
                            .into(),
                    );
                }
                (Amount::ZERO, all_seller)
            } else {
                (paid_buyer, due_seller)
            };
            let given = |v: Option<Amount>, field: &str| Credit {
                amount: v.unwrap_or(Amount::ZERO),
                origin: Origin::Statement,
                basis: match v {
                    Some(_) => stated_field(field),
                    None => format!(
                        "{} — the statement states the other property-tax credit and not this \
                         one",
                        Amount::ZERO.money()
                    ),
                },
            };
            (
                given(seller, "property_tax_credit_to_seller"),
                given(buyer, "property_tax_credit_to_buyer"),
                excluded,
                included,
            )
        }
    };
    let adjustment = (to_seller.amount - excluded) + (included - to_buyer.amount);
    let amount_realized_basis = if adjustment.is_zero() {
        format!(
            "amount realized {} — the sale price net of selling costs: the property-tax credits \
             are the § 164(d) shares, so the reimbursement the seller receives is left out \
             (§ 1001(b)(1)) and the seller's tax the buyer pays is offset by the credit for it \
             (§ 1001(b)(2))",
            contract.money()
        )
    } else {
        format!(
            "amount realized {} = {} (the sale price net of selling costs) + ({} credited to the \
             seller − {} the buyer's share of the tax the seller paid, § 1001(b)(1)) + ({} the \
             seller's share of the tax the buyer pays, § 1001(b)(2) − {} credited to the buyer) \
             — Reg. § 1.1001-1(b): the credits differ from the § 164(d) shares, and the \
             difference is price",
            (contract + adjustment).money(),
            contract.money(),
            to_seller.amount.money(),
            excluded.money(),
            included.money(),
            to_buyer.amount.money()
        )
    };

    // ---- the rent.
    let rent = match statement.rent_credit_to_buyer {
        Some(stated) => {
            let placed = computed.is_some_and(|c| {
                c.properties
                    .iter()
                    .any(PropertyClosing::stated_rent_on_worksheet)
            });
            if !placed {
                notes.push(
                    "the settlement statement's rent_credit_to_buyer is not taken off a \
                     worksheet (the projection is off, more than one property closes, no rent \
                     for the closing month is on the worksheet, or the worksheet's rents line \
                     was held): it lowers the cash at close, and the rents line is the owner's \
                     to reduce"
                        .into(),
                );
            }
            Credit {
                amount: stated,
                origin: Origin::Statement,
                basis: stated_field("rent_credit_to_buyer"),
            }
        }
        None => {
            let total: Amount =
                computed.map_or(Amount::ZERO, |c| c.rents().map(|r| r.computed).sum());
            match computed.map(|c| c.rents().map(RentProration::basis).collect::<Vec<_>>()) {
                Some(bases) if !bases.is_empty() => Credit {
                    amount: total,
                    origin: Origin::Computed,
                    basis: bases.join("; "),
                },
                _ => Credit {
                    amount: Amount::ZERO,
                    origin: Origin::NotKnown,
                    basis: "no rent for the closing month is received or projected, and the \
                            statement gives no rent_credit_to_buyer"
                        .into(),
                },
            }
        }
    };

    // ---- the deposits.
    let deposits = match statement.deposits_transferred {
        Some(d) => Credit {
            amount: d,
            origin: Origin::Statement,
            basis: format!(
                "{}: a security deposit held to be returned is not the seller's income (Pub. \
                 527), and handed to the buyer it lowers the cash at close but not the amount \
                 realized — the buyer takes over the duty to return it (Reg. § 1.1001-2(a)(1))",
                stated_field("deposits_transferred")
            ),
        },
        None => Credit {
            amount: Amount::ZERO,
            origin: Origin::NotKnown,
            basis: "no deposits_transferred given: a tenant's security deposit handed to the \
                    buyer at the close lowers the cash at close (no captured row sizes it)"
                .into(),
        },
    };

    let cash_adjustment = to_seller.amount - to_buyer.amount - rent.amount - deposits.amount;
    Some(Settlement {
        contract,
        property_tax_credit_to_seller: to_seller,
        property_tax_credit_to_buyer: to_buyer,
        rent_credit_to_buyer: rent,
        deposits_transferred: deposits,
        buyer_share_seller_paid: excluded,
        seller_share_buyer_pays: included,
        amount_realized_adjustment: adjustment,
        amount_realized_basis,
        cash_adjustment,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimate::scenario::ClosingStatement;

    fn ymd(s: &str) -> Ymd {
        Ymd::parse(s).unwrap()
    }

    fn dollars(d: i64) -> Amount {
        Amount::from_dollars(d)
    }

    fn bill(date: &str, d: i64, status: BillStatus) -> Bill {
        Bill {
            label: format!("County {date}"),
            date: Some(ymd(date)),
            amount: dollars(d),
            status,
            source: "escrow_schedule".into(),
        }
    }

    /// The sale settled against `computed`, passed as the engine passes
    /// the projection's.
    fn settled(
        statement: Option<ClosingStatement>,
        computed: Option<Computed>,
    ) -> Option<Settlement> {
        let sale = RentalSale {
            sale_price: dollars(300_000),
            selling_costs: dollars(18_000),
            cost_basis: Some(dollars(250_000)),
            closing_statement: statement,
            ..RentalSale::default()
        };
        settle(&sale, computed.as_ref())
    }

    /// One property's computation, its rent credit on the worksheet.
    fn computed(tax: TaxApportionment, rent: Option<RentProration>) -> Computed {
        Computed {
            close: tax.close,
            properties: vec![PropertyClosing {
                property: "Sample St 100".into(),
                tax: Some(tax),
                rent_on_worksheet: rent.is_some(),
                rent,
            }],
        }
    }

    /// A December 15 close after the November disbursement: the seller paid
    /// the year, deducts January 1–December 14, and the buyer reimburses
    /// December 15–31 — excluded from the amount realized.
    #[test]
    fn a_december_close_after_the_disbursement_reimburses_the_seller() {
        let t = TaxApportionment::new(
            ymd("2026-12-15"),
            vec![bill("2026-11-20", 3_650, BillStatus::Paid)],
        );
        // 348 of 365 days: 3,650 × 348 / 365 = 3,480.00.
        assert_eq!((t.seller_days, t.year_days), (348, 365));
        assert_eq!(t.seller_share(), dollars(3_480));
        assert_eq!(t.buyer_share_of(BillStatus::Paid), dollars(170));
        assert_eq!(t.adjustment(), dollars(-170));
        assert!(t
            .basis()
            .contains("348 of 365 days (January 1 to 2026-12-14)"));
        assert!(t.basis().contains("the buyer's $170.00 comes off"));

        let s = settled(None, Some(computed(t, None))).unwrap();
        assert_eq!(s.property_tax_credit_to_seller.amount, dollars(170));
        assert_eq!(s.property_tax_credit_to_seller.origin, Origin::Computed);
        assert!(s
            .property_tax_credit_to_seller
            .basis
            .contains("§ 1001(b)(1)"));
        assert_eq!(s.property_tax_credit_to_buyer.amount, Amount::ZERO);
        assert_eq!(s.amount_realized_adjustment, Amount::ZERO);
        assert_eq!(s.amount_realized(), dollars(282_000));
        assert_eq!(s.cash_adjustment, dollars(170));
    }

    /// An October 15 close before the November disbursement: the buyer pays
    /// the bill, the seller deducts January 1–October 14 and credits it to
    /// the buyer — included in, and offset within, the amount realized.
    #[test]
    fn an_october_close_before_the_disbursement_credits_the_buyer() {
        let t = TaxApportionment::new(
            ymd("2026-10-15"),
            vec![bill("2026-11-20", 3_650, BillStatus::Due)],
        );
        // 287 of 365 days: 3,650 × 287 / 365 = 2,870.00.
        assert_eq!(t.seller_days, 287);
        assert_eq!(t.seller_share(), dollars(2_870));
        assert_eq!(t.on_worksheet(), Amount::ZERO);
        assert_eq!(t.adjustment(), dollars(2_870));
        assert!(t.basis().contains("§ 164(d)(2)(A)"));

        let s = settled(None, Some(computed(t, None))).unwrap();
        assert_eq!(s.property_tax_credit_to_buyer.amount, dollars(2_870));
        assert!(s
            .property_tax_credit_to_buyer
            .basis
            .contains("§ 1001(b)(2)"));
        assert_eq!(s.seller_share_buyer_pays, dollars(2_870));
        assert_eq!(s.amount_realized(), dollars(282_000));
        assert_eq!(s.cash_adjustment, dollars(-2_870));
    }

    /// A January 1 close: the whole year is the buyer's.
    #[test]
    fn a_new_years_day_close_leaves_the_seller_nothing() {
        let t = TaxApportionment::new(
            ymd("2028-01-01"),
            vec![bill("2028-11-20", 3_660, BillStatus::Due)],
        );
        assert_eq!((t.seller_days, t.year_days), (0, 366));
        assert_eq!(t.seller_share(), Amount::ZERO);
        // No seller days, so no range of them is named.
        let basis = t.basis();
        assert!(basis.contains("— 0 of 366 days, $0.00 of the"), "{basis}");
        assert!(!basis.contains("January 1 to"), "{basis}");
    }

    #[test]
    fn the_statements_figures_win_and_their_difference_is_price() {
        let t = TaxApportionment::new(
            ymd("2026-10-15"),
            vec![bill("2026-11-20", 3_650, BillStatus::Due)],
        );
        let rent = RentProration::new(ymd("2026-10-15"), dollars(3_100), None);
        // The closing agent prorated last year's smaller bill: 2,800.
        let statement = ClosingStatement {
            property_tax_credit_to_buyer: Some(dollars(2_800)),
            rent_credit_to_buyer: Some(dollars(1_700)),
            deposits_transferred: Some(dollars(3_000)),
            ..ClosingStatement::default()
        };
        let s = settled(Some(statement), Some(computed(t, rent))).unwrap();
        assert_eq!(s.property_tax_credit_to_buyer.origin, Origin::Statement);
        assert_eq!(s.property_tax_credit_to_buyer.amount, dollars(2_800));
        assert_eq!(s.property_tax_credit_to_seller.amount, Amount::ZERO);
        // The buyer pays the seller's 2,870 but credited only 2,800: the
        // 70 difference is price (Reg. § 1.1001-1(b)(2)).
        assert_eq!(s.amount_realized_adjustment, dollars(70));
        assert_eq!(s.amount_realized(), dollars(282_070));
        assert!(s.amount_realized_basis.contains("the difference is price"));
        assert_eq!(s.rent_credit_to_buyer.amount, dollars(1_700));
        assert_eq!(s.deposits_transferred.amount, dollars(3_000));
        assert!(s
            .deposits_transferred
            .basis
            .contains("Reg. § 1.1001-2(a)(1)"));
        assert_eq!(s.cash_adjustment, dollars(-2_800 - 1_700 - 3_000));
        // The rent figure was not placed on a worksheet here: said so.
        assert!(s
            .notes
            .iter()
            .any(|n| n.contains("not taken off a worksheet")));
    }

    /// A stated rent credit counts as on the worksheet only when the landing
    /// says it put it there — not because a computation carries the figure.
    #[test]
    fn a_stated_rent_credit_is_placed_only_where_the_landing_put_it() {
        let close = ymd("2026-10-15");
        let t = TaxApportionment::new(close, vec![bill("2026-11-20", 3_650, BillStatus::Due)]);
        let statement = ClosingStatement {
            rent_credit_to_buyer: Some(dollars(1_650)),
            ..ClosingStatement::default()
        };
        let rent = RentProration::new(close, dollars(3_100), Some(dollars(1_650)));
        let mut c = computed(t, rent);
        let s = settled(Some(statement.clone()), Some(c.clone())).unwrap();
        assert!(!s
            .notes
            .iter()
            .any(|n| n.contains("not taken off a worksheet")));
        // The landing held the rents line (an owner edit): the credit still
        // lowers the cash, and the note says the worksheet did not take it.
        c.properties[0].rent_on_worksheet = false;
        let s = settled(Some(statement), Some(c)).unwrap();
        assert!(s
            .notes
            .iter()
            .any(|n| n.contains("not taken off a worksheet")));
        assert_eq!(s.rent_credit_to_buyer.amount, dollars(1_650));
        assert_eq!(s.cash_adjustment, dollars(-2_870 - 1_650));
    }

    /// No reimbursement for a tax the seller paid: the price is deemed to
    /// include it (Reg. § 1.1001-1(b)(4) Example 1: $49,250).
    #[test]
    fn a_statement_with_no_reimbursement_lowers_the_amount_realized() {
        let t = TaxApportionment::new(
            ymd("2026-12-15"),
            vec![bill("2026-11-20", 3_650, BillStatus::Paid)],
        );
        let statement = ClosingStatement {
            property_tax_credit_to_seller: Some(Amount::ZERO),
            ..ClosingStatement::default()
        };
        let s = settled(Some(statement), Some(computed(t, None))).unwrap();
        assert_eq!(s.amount_realized_adjustment, dollars(-170));
        assert_eq!(s.cash_adjustment, Amount::ZERO);
    }

    /// The statement says which side paid when the projection dated it the
    /// other way.
    #[test]
    fn the_statements_direction_decides_who_paid() {
        let t = TaxApportionment::new(
            ymd("2026-11-15"),
            vec![bill("2026-11-20", 3_650, BillStatus::Due)],
        );
        // The escrow paid early: the buyer reimburses Nov 15–Dec 31.
        let statement = ClosingStatement {
            property_tax_credit_to_seller: Some(dollars(470)),
            ..ClosingStatement::default()
        };
        let s = settled(Some(statement), Some(computed(t, None))).unwrap();
        // 3,650 × 318/365 = 3,180 seller; 470 buyer.
        assert_eq!(s.buyer_share_seller_paid, dollars(470));
        assert_eq!(s.seller_share_buyer_pays, Amount::ZERO);
        assert_eq!(s.amount_realized_adjustment, Amount::ZERO);
        assert!(s
            .notes
            .iter()
            .any(|n| n.contains("taken as paid by the seller")));
    }

    #[test]
    fn an_unplaced_bill_is_deducted_but_its_credit_is_left_to_the_statement() {
        let t = TaxApportionment::new(
            ymd("2026-12-15"),
            vec![Bill {
                label: "the 2025 Form 1098 box 10".into(),
                date: None,
                amount: dollars(3_650),
                status: BillStatus::Unknown,
                source: "form_1098".into(),
            }],
        );
        assert_eq!(t.adjustment(), dollars(3_480));
        assert!(t.basis().contains("left to the settlement statement"));
        let s = settled(None, Some(computed(t.clone(), None))).unwrap();
        assert_eq!(s.cash_adjustment, Amount::ZERO);
        assert!(s.notes.iter().any(|n| n.contains("is not known")));
        // The statement places it: a credit to the buyer means the buyer
        // pays the bill, and its 3,480 credit is the seller's share.
        let statement = ClosingStatement {
            property_tax_credit_to_buyer: Some(dollars(3_480)),
            ..ClosingStatement::default()
        };
        let s = settled(Some(statement), Some(computed(t, None))).unwrap();
        assert_eq!(s.seller_share_buyer_pays, dollars(3_480));
        assert_eq!(s.amount_realized_adjustment, Amount::ZERO);
        assert_eq!(s.cash_adjustment, dollars(-3_480));
    }

    #[test]
    fn rent_is_prorated_from_the_close_day_to_the_months_end() {
        // A $3,100 rent, close October 15: 17 of 31 days are the buyer's.
        let r = RentProration::new(ymd("2026-10-15"), dollars(3_100), None).unwrap();
        assert_eq!((r.buyer_days, r.month_days), (17, 31));
        assert_eq!(r.credit(), dollars(1_700));
        assert!(r.basis().contains("17 of 31 days"));
        // The statement's figure wins.
        let r =
            RentProration::new(ymd("2026-10-15"), dollars(3_100), Some(dollars(1_650))).unwrap();
        assert_eq!(r.credit(), dollars(1_650));
        assert!(r.basis().contains("settlement statement"));
        // No rent for the month on the worksheet: nothing comes off it,
        // stated or not.
        assert!(RentProration::new(ymd("2026-10-15"), Amount::ZERO, None).is_none());
        assert!(RentProration::new(ymd("2026-10-15"), Amount::ZERO, Some(dollars(900))).is_none());
    }

    #[test]
    fn without_computed_shares_the_statements_credits_are_the_shares() {
        let statement = ClosingStatement {
            property_tax_credit_to_buyer: Some(dollars(2_800)),
            ..ClosingStatement::default()
        };
        let s = settled(Some(statement), None).unwrap();
        assert_eq!(s.amount_realized_adjustment, Amount::ZERO);
        assert_eq!(s.cash_adjustment, dollars(-2_800));
        assert!(s
            .notes
            .iter()
            .any(|n| n.contains("taken as the § 164(d) shares")));
        // Nothing at all: nothing to settle.
        assert!(settled(None, None).is_none());
    }
}
