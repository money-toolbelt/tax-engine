//! The **foreign tax credit** on foreign tax a fund or a security paid at
//! source (1099-DIV box 7, 1099-INT box 6) — the scenario's
//! `foreign_tax_paid`, filled from the brokerage feeds' tax rows or recorded
//! from a filed form.
//!
//! What this module decides, per IRC § 904(j) and the Form 1116
//! instructions ("Election To Claim the Foreign Tax Credit Without Filing
//! Form 1116"):
//!
//! - **At or under the limit, the credit is taken without Form 1116.** The
//!   § 904(j) election applies when all of the year's foreign-source income
//!   is qualified passive income (passive category income, § 904(d)(2)(B))
//!   reported on a payee statement (a 1099-DIV, 1099-INT or similar), and
//!   the creditable foreign taxes are at most $300, or $600 on a joint
//!   return (§ 904(j)(2)(B); not indexed). The § 904 limitation then does
//!   not apply, and the credit is the smaller of the foreign tax and the
//!   regular tax (Form 1040 line 16): Schedule 3 line 1. Unused foreign tax
//!   of an election year carries neither back nor forward (§ 904(j)(1)).
//! - **Above the limit, no credit is taken.** The credit then needs Form
//!   1116 and its § 904(d) limitation by category, which this estimate does
//!   not build. The tax is carried and named as needing Form 1116, and the
//!   credit is left out: the conservative reading, which overstates the tax
//!   by at most the foreign tax paid.
//! - **The premises are named, not checked.** The feeds carry only the
//!   payee statements' income, so the estimate cannot see other
//!   foreign-source income (foreign wages, a foreign rental) that would
//!   rule the election out; and a tax on a dividend is creditable only when
//!   the shares were held at least 16 days of the 31-day window around the
//!   ex-dividend date (§ 901(k)(1)), which no feed states. Both ride the
//!   result's sentence.
//! - **The AMT credit equals the regular one.** Under the election the AMT
//!   foreign tax credit is the Schedule 3 line 1 credit (Form 6251
//!   instructions, line 8), and Form 6251 line 10 takes the same credit off
//!   the regular tax, so the credit never changes the AMT.
//!
//! The itemized deduction of foreign income tax (§ 164(a)(3), elected under
//! § 275(a)(4) in place of the credit) is not modeled: a dollar of credit is
//! worth more than a dollar of deduction at any marginal rate.

use super::amount::Amount;

/// Which way the foreign tax is treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path {
    /// No foreign tax paid.
    None,
    /// At or under the § 904(j) limit: credited without Form 1116.
    Direct,
    /// Over the limit: the credit needs Form 1116, which this estimate does
    /// not build, so none is taken.
    NeedsForm1116,
}

impl Path {
    pub fn as_str(self) -> &'static str {
        match self {
            Path::None => "none",
            Path::Direct => "direct",
            Path::NeedsForm1116 => "form_1116",
        }
    }
}

/// The year's foreign tax and the credit taken for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignTaxCredit {
    /// `foreign_tax_paid`: the tax the payee statements show (box 7).
    pub paid: Amount,
    /// The § 904(j) limit for the filing status.
    pub limit: Amount,
    pub path: Path,
    /// Schedule 3 line 1: the credit used against the regular tax.
    pub credit: Amount,
    /// Foreign tax paid and not credited here: above the regular tax under
    /// the election (lost, § 904(j)(1)), or the whole tax on the Form 1116
    /// path (not taken in this estimate).
    pub not_credited: Amount,
}

impl ForeignTaxCredit {
    /// The engine-owned sentence a surface quotes, `None` without foreign
    /// tax: the path taken, its premises, and what was left out.
    pub fn sentence(&self) -> Option<String> {
        let paid = self.paid.money();
        let limit = self.limit.money();
        match self.path {
            Path::None => None,
            Path::Direct => {
                let mut s = format!(
                    "{paid} of foreign tax paid is credited without Form 1116 (Schedule 3 line \
                     1: {}), under the § 904(j) election for foreign tax of {limit} or less. The \
                     election assumes the payee statements' dividends and interest are all of \
                     the year's foreign-source income, and that each dividend's shares were \
                     held at least 16 days of the 31-day window around its ex-dividend date \
                     (§ 901(k)); a tax that misses either is not creditable this way",
                    self.credit.money()
                );
                if self.not_credited.is_positive() {
                    s.push_str(&format!(
                        ". {} of it exceeds the regular tax and is lost: an election year's \
                         foreign tax carries neither back nor forward (§ 904(j)(1))",
                        self.not_credited.money()
                    ));
                }
                Some(s)
            }
            Path::NeedsForm1116 => Some(format!(
                "{paid} of foreign tax paid exceeds the § 904(j) limit of {limit}, so its \
                 credit needs Form 1116 and the § 904(d) limitation, which this estimate does \
                 not build. No credit is taken: the conservative reading, which overstates the \
                 tax by at most {paid}. Form 1116 with the funds' foreign-source income (each \
                 fund's year-end tax supplement) sets the credit"
            )),
        }
    }
}

/// The credit for `paid` under the election's `limit` (the params file's
/// `foreign_tax_credit.de_minimis` for the filing status), against
/// `regular_tax`: Form 1040 line 16 (Form 1116 instructions, line 20 — the
/// regular tax, without the § 1411 net investment income tax).
pub fn credit(paid: Amount, limit: Amount, regular_tax: Amount) -> ForeignTaxCredit {
    let paid_positive = paid.clamp_low();
    let (path, credit) = if !paid_positive.is_positive() {
        (Path::None, Amount::ZERO)
    } else if paid_positive <= limit {
        (Path::Direct, paid_positive.min(regular_tax.clamp_low()))
    } else {
        (Path::NeedsForm1116, Amount::ZERO)
    };
    ForeignTaxCredit {
        paid,
        limit,
        path,
        credit,
        not_credited: paid_positive - credit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimate::params::Params;
    use crate::estimate::FilingStatus;

    fn d(dollars: i64) -> Amount {
        Amount::from_dollars(dollars)
    }

    /// § 904(j)(2)(B): $300, $600 joint, in every year's params (statutory,
    /// not indexed).
    #[test]
    fn the_limit_is_300_or_600_joint() {
        for year in [2026, 2027] {
            let params = Params::load(year).unwrap();
            let limit = &params.foreign_tax_credit.value.de_minimis;
            assert_eq!(*limit.get(FilingStatus::Mfj), d(600));
            for s in [FilingStatus::Mfs, FilingStatus::Single, FilingStatus::Hoh] {
                assert_eq!(*limit.get(s), d(300));
            }
        }
    }

    #[test]
    fn under_the_limit_the_tax_is_credited_up_to_the_regular_tax() {
        let c = credit(d(250), d(300), d(9_000));
        assert_eq!(c.path, Path::Direct);
        assert_eq!(c.credit, d(250));
        assert_eq!(c.not_credited, Amount::ZERO);
        let s = c.sentence().unwrap();
        assert!(s.contains("credited without Form 1116"), "{s}");
        assert!(s.contains("§ 901(k)") && !s.contains("lost"), "{s}");

        // At the limit exactly, still the election.
        let c = credit(d(600), d(600), d(9_000));
        assert_eq!((c.path, c.credit), (Path::Direct, d(600)));

        // Limited to the regular tax; the rest is lost.
        let c = credit(d(250), d(300), d(100));
        assert_eq!(c.credit, d(100));
        assert_eq!(c.not_credited, d(150));
        assert!(c
            .sentence()
            .unwrap()
            .contains("$150.00 of it exceeds the regular tax"));
    }

    #[test]
    fn over_the_limit_no_credit_is_taken_and_form_1116_is_named() {
        let over = Amount::parse("300.01").unwrap();
        let c = credit(over, d(300), d(9_000));
        assert_eq!(c.path, Path::NeedsForm1116);
        assert_eq!(c.credit, Amount::ZERO);
        assert_eq!(c.not_credited, over);
        let s = c.sentence().unwrap();
        assert!(
            s.contains("needs Form 1116") && s.contains("conservative"),
            "{s}"
        );
        // The same tax under a joint return's limit is credited.
        assert_eq!(credit(over, d(600), d(9_000)).path, Path::Direct);
    }

    #[test]
    fn no_foreign_tax_is_no_credit_and_no_sentence() {
        let c = credit(Amount::ZERO, d(600), d(9_000));
        assert_eq!(
            (c.path, c.credit, c.not_credited),
            (Path::None, Amount::ZERO, Amount::ZERO)
        );
        assert!(c.sentence().is_none());
        // A net refund of foreign tax is no credit either.
        assert_eq!(credit(d(-5), d(600), d(9_000)).path, Path::None);
    }
}
