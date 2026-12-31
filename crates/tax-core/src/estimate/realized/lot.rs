//! Specific identification: the lot a provider names for a sale
//! ([`LotRef`]), and which open lot a close takes ([`next_lot`]).

use std::collections::VecDeque;

use super::compute::{prorate, Lot};
use crate::estimate::amount::Amount;

/// A lot as the provider identifies it: the key its opening and its sales
/// share, the day the shares were acquired, and on a sale the basis of the
/// shares it closes. A sale whose key no open lot carries (part of a lot an
/// earlier year's capture read whole) closes a lot acquired that day whose
/// basis for those shares is the one it names, then any lot acquired that
/// day, then first in, first out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LotRef {
    pub key: String,
    pub acquired: String,
    /// On a sale, the basis of the shares it closes, as the provider states
    /// it (positive); `None` on an opening.
    pub cost: Option<Amount>,
    /// The provider lists one purchase as several lots (Wealthfront's
    /// exports list the part of a purchase it sold apart from the part it
    /// holds), so its lots of one book, symbol and day are one purchase
    /// (`wash::Purchase`) and never each other's wash replacement. A
    /// provider whose lots are each their own purchase leaves it `false`.
    pub split_purchase: bool,
}

/// The queue position of the next lot a close of `direction` takes for
/// `wanted` shares: the lot the sale names ([`LotRef::key`]); else one
/// acquired on the day it names whose basis for those shares is the cost it
/// names (within a cent), so same-day lots of different basis are told
/// apart; else any lot acquired that day; else the oldest.
pub(super) fn next_lot(
    queue: &VecDeque<Lot>,
    direction: i8,
    named: Option<&LotRef>,
    wanted: i64,
) -> Option<usize> {
    let open = |lot: &Lot| lot.direction == direction;
    let that_day = |lot: &Lot, r: &LotRef| open(lot) && lot.date == r.acquired;
    let fits = |lot: &Lot, cost: Amount| {
        lot.qty_remaining >= wanted
            && (prorate(lot.net_total, wanted, lot.qty_total).abs() - cost).abs()
                <= Amount::from_cents(1)
    };
    named
        .and_then(|r| {
            queue
                .iter()
                .position(|lot| open(lot) && lot.key.as_deref() == Some(r.key.as_str()))
                .or_else(|| {
                    let cost = r.cost?;
                    queue
                        .iter()
                        .position(|lot| that_day(lot, r) && fits(lot, cost))
                })
                .or_else(|| queue.iter().position(|lot| that_day(lot, r)))
        })
        .or_else(|| queue.iter().position(open))
}
