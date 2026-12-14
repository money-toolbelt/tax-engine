//! When each issuer must furnish a recipient statement — the checklist's
//! due dates. The table is DATA (`params/due-dates.json`, committed, every
//! rule cited); this module only parses it, picks the rule for a form and an
//! issuer kind, and turns a rule into a calendar date for a tax year. The
//! dates are statutory and year-independent ("January 31 of the following
//! year"); what changes per year is the weekday they land on, which the
//! next-business-day roll (IRC §7503) handles here.

use crate::error::CliError;
use serde::{Deserialize, Serialize};

use crate::core::time::{days_from_civil, days_in_month, iso_from_days, weekday};
use crate::store::norm;

pub const DUE_DATES_SCHEMA: &str = "tax-due-dates/v1";
const DUE_DATES_JSON: &str = include_str!("../params/due-dates.json");

/// A month and day in the year after the tax year.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct MonthDay {
    pub month: u8,
    pub day: u8,
}

/// One row of the table: the forms it covers, the issuer kinds it is limited
/// to (empty = any issuer), the statutory date and its citation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DueRule {
    pub id: String,
    pub forms: Vec<String>,
    #[serde(default)]
    pub kinds: Vec<String>,
    pub month: u8,
    pub day: u8,
    /// Days added to month/day before the business-day roll ("30 days after
    /// January 31").
    #[serde(default)]
    pub offset_days: u16,
    /// The latest date when the issuer extends its own return (K-1s).
    #[serde(default)]
    pub extended: Option<MonthDay>,
    pub source: String,
    pub url: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollRule {
    pub rule: String,
    pub source: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DueTable {
    pub schema: String,
    pub description: String,
    pub rolls_forward: RollRule,
    pub rules: Vec<DueRule>,
}

/// Parse and validate the committed table. A bad row (an impossible date, a
/// rule with no forms) is an error naming the row, never a silent skip.
pub fn load() -> Result<DueTable, CliError> {
    parse(DUE_DATES_JSON)
}

fn parse(raw: &str) -> Result<DueTable, CliError> {
    let bad = |m: String| CliError::Other(format!("params/due-dates.json: {m}"));
    let table: DueTable = serde_json::from_str(raw).map_err(|e| bad(format!("corrupt: {e}")))?;
    if table.schema != DUE_DATES_SCHEMA {
        return Err(bad(format!(
            "declares schema `{}`, expected `{DUE_DATES_SCHEMA}`",
            table.schema
        )));
    }
    for r in &table.rules {
        if r.forms.is_empty() {
            return Err(bad(format!("rule `{}` names no forms", r.id)));
        }
        let dates = std::iter::once(MonthDay {
            month: r.month,
            day: r.day,
        })
        .chain(r.extended);
        for md in dates {
            // 2027 is not a leap year, so February 29 fails here — a
            // statutory date that exists only some years is not one.
            if !(1..=12).contains(&md.month)
                || md.day == 0
                || md.day > days_in_month(2027, md.month)
            {
                return Err(bad(format!(
                    "rule `{}` has an impossible date {:02}-{:02}",
                    r.id, md.month, md.day
                )));
            }
        }
    }
    Ok(table)
}

impl DueTable {
    /// The rule for `form` from an issuer of registry kind `kind`: the first
    /// row naming the form (normalized, so `1099b` = `1099-B`) whose `kinds`
    /// is empty or contains the kind. `None` for a form the table does not
    /// cover (a receipt, a bill) — no date is better than a guessed one.
    pub fn rule_for(&self, form: &str, kind: &str) -> Option<&DueRule> {
        let form = norm(form);
        let kind = kind.trim();
        self.rules.iter().find(|r| {
            r.forms.iter().any(|f| norm(f) == form)
                && (r.kinds.is_empty() || r.kinds.iter().any(|k| k == kind))
        })
    }
}

impl DueRule {
    /// The furnishing date for `tax_year` (ISO), rolled to a business day.
    pub fn due(&self, tax_year: u16) -> String {
        due_on(tax_year, self.month, self.day, self.offset_days)
    }

    /// The extended furnishing date for `tax_year`, when the rule has one.
    pub fn extended_due(&self, tax_year: u16) -> Option<String> {
        self.extended
            .map(|md| due_on(tax_year, md.month, md.day, 0))
    }

    /// The statutory date in words, before the roll: "Jan 31", "Jan 31 + 30
    /// days".
    pub fn statutory(&self) -> String {
        let base = format!("{} {}", MONTHS[usize::from(self.month) - 1], self.day);
        if self.offset_days == 0 {
            base
        } else {
            format!("{base} + {} days", self.offset_days)
        }
    }
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn due_on(tax_year: u16, month: u8, day: u8, offset: u16) -> String {
    let base = days_from_civil(i64::from(tax_year) + 1, u32::from(month), u32::from(day))
        + i64::from(offset);
    let rolled = next_business_day(base);
    iso_from_days(rolled).unwrap_or_default()
}

/// `day` itself when it is a business day, else the next one: Saturdays,
/// Sundays and legal holidays move forward (IRC §7503).
pub fn next_business_day(mut day: i64) -> i64 {
    while !is_business_day(day) {
        day += 1;
    }
    day
}

fn is_business_day(day: i64) -> bool {
    let wd = weekday(day);
    wd != 0 && wd != 6 && !is_legal_holiday(day)
}

/// A legal holiday in the District of Columbia, as observed — §7503 counts
/// those. The federal list is 5 U.S.C. §6103(a); D.C. adds Emancipation Day,
/// April 16 (D.C. Code §1-612.02), which is why a filing deadline sometimes
/// moves off April 15. A fixed-date holiday on a Saturday is observed the
/// Friday before, on a Sunday the Monday after. Inauguration Day (January 20
/// every fourth year) is left out: no furnishing date can roll onto it.
fn is_legal_holiday(day: i64) -> bool {
    // the observed Friday of a Saturday January 1 falls in the year before
    let year = civil_year(day);
    [year, year + 1]
        .iter()
        .any(|&y| observed_holidays(y).contains(&day))
}

fn observed_holidays(year: i64) -> Vec<i64> {
    let fixed = [(1, 1), (4, 16), (6, 19), (7, 4), (11, 11), (12, 25)];
    let mut out: Vec<i64> = fixed
        .iter()
        .map(|&(m, d)| {
            let day = days_from_civil(year, m, d);
            match weekday(day) {
                6 => day - 1,
                0 => day + 1,
                _ => day,
            }
        })
        .collect();
    // Monday holidays: MLK Day, Washington's Birthday, Memorial Day, Labor
    // Day, Columbus Day; Thanksgiving is the fourth Thursday of November.
    out.push(nth_weekday(year, 1, 1, 3));
    out.push(nth_weekday(year, 2, 1, 3));
    out.push(last_weekday(year, 5, 1));
    out.push(nth_weekday(year, 9, 1, 1));
    out.push(nth_weekday(year, 10, 1, 2));
    out.push(nth_weekday(year, 11, 4, 4));
    out
}

/// The `n`th `wd` (0 = Sunday) of a month.
fn nth_weekday(year: i64, month: u32, wd: u8, n: i64) -> i64 {
    let first = days_from_civil(year, month, 1);
    let shift = (i64::from(wd) - i64::from(weekday(first))).rem_euclid(7);
    first + shift + 7 * (n - 1)
}

/// The last `wd` of a month.
fn last_weekday(year: i64, month: u32, wd: u8) -> i64 {
    let (ny, nm) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let last = days_from_civil(ny, nm, 1) - 1;
    last - (i64::from(weekday(last)) - i64::from(wd)).rem_euclid(7)
}

fn civil_year(day: i64) -> i64 {
    iso_from_days(day)
        .and_then(|s| s.get(..4).and_then(|y| y.parse().ok()))
        .unwrap_or(1970)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::time::iso_days;

    fn d(iso: &str) -> i64 {
        iso_days(iso).unwrap()
    }

    #[test]
    fn the_committed_table_parses_and_every_rule_is_cited() {
        let t = load().unwrap();
        assert!(!t.rules.is_empty());
        for r in &t.rules {
            assert!(!r.source.trim().is_empty(), "{} has no source", r.id);
            assert!(r.url.starts_with("https://"), "{} has no URL", r.id);
        }
        let mut ids: Vec<&str> = t.rules.iter().map(|r| r.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), t.rules.len(), "rule ids are unique");
    }

    /// Two any-issuer rules naming the same form would make the second one
    /// dead: the first always wins.
    #[test]
    fn no_form_has_two_any_issuer_rules() {
        let t = load().unwrap();
        let mut seen: Vec<String> = Vec::new();
        for r in t.rules.iter().filter(|r| r.kinds.is_empty()) {
            for f in &r.forms {
                let n = norm(f);
                assert!(!seen.contains(&n), "{f} is in two any-issuer rules");
                seen.push(n);
            }
        }
    }

    #[test]
    fn parse_rejects_impossible_dates_and_empty_rules() {
        let row = |forms: &str, m: u8, day: u8| {
            format!(
                r#"{{"schema":"tax-due-dates/v1","description":"","rolls_forward":{{"rule":"","source":"","url":""}},
                "rules":[{{"id":"x","forms":{forms},"month":{m},"day":{day},"source":"s","url":"u"}}]}}"#
            )
        };
        assert!(parse(&row(r#"["W-2"]"#, 1, 31)).is_ok());
        assert!(parse(&row(r#"["W-2"]"#, 2, 30)).is_err());
        assert!(parse(&row(r#"["W-2"]"#, 2, 29)).is_err());
        assert!(parse(&row(r#"["W-2"]"#, 13, 1)).is_err());
        assert!(parse(&row("[]", 1, 31)).is_err());
        assert!(parse(&row(r#"["W-2"]"#, 1, 31).replace("/v1", "/v9")).is_err());
    }

    /// The TY2026 dates docs/forms/README.md lists as computed: Jan 31 2027
    /// is a Sunday, Feb 15 is Washington's Birthday, May 31 is Memorial Day.
    #[test]
    fn tax_year_2026_dates_roll_to_the_next_business_day() {
        let t = load().unwrap();
        let due = |form: &str, kind: &str| t.rule_for(form, kind).unwrap().due(2026);
        assert_eq!(due("W-2", "employer"), "2027-02-01");
        assert_eq!(due("1098", "mortgage-servicer"), "2027-02-01");
        assert_eq!(due("1098-E", "loan-servicer"), "2027-02-01");
        assert_eq!(due("1099-INT", "bank"), "2027-02-01");
        assert_eq!(due("1099-B", "brokerage"), "2027-02-16");
        assert_eq!(due("1099-DIV", "brokerage"), "2027-02-16");
        assert_eq!(due("1099-INT", "brokerage"), "2027-02-16");
        assert_eq!(due("1099", "brokerage"), "2027-02-16");
        assert_eq!(due("1099-DA", "crypto-exchange"), "2027-02-16");
        assert_eq!(due("1099-B", "other"), "2027-02-16");
        assert_eq!(due("K-1", "platform"), "2027-03-15");
        assert_eq!(due("1095-C", "employer"), "2027-03-02");
        assert_eq!(due("5498", "retirement"), "2027-06-01");
        let k1 = t.rule_for("K-1", "other").unwrap();
        assert_eq!(k1.extended_due(2026).as_deref(), Some("2027-09-15"));
        assert_eq!(
            t.rule_for("W-2", "employer").unwrap().extended_due(2026),
            None
        );
    }

    #[test]
    fn forms_match_normalized_and_unknown_forms_have_no_rule() {
        let t = load().unwrap();
        assert_eq!(
            t.rule_for("1099b", "brokerage").unwrap().id,
            "broker-statement"
        );
        assert_eq!(t.rule_for("w2", "employer").unwrap().id, "w-2");
        assert_eq!(
            t.rule_for("K-1 (1041)", "other").unwrap().id,
            "k-1-estate-trust"
        );
        assert!(t.rule_for("receipt", "pharmacy").is_none());
        assert!(t.rule_for("(unspecified)", "other").is_none());
        assert_eq!(
            t.rule_for("1095-B", "insurer").unwrap().statutory(),
            "Jan 31 + 30 days"
        );
        assert_eq!(t.rule_for("W-2", "employer").unwrap().statutory(), "Jan 31");
    }

    #[test]
    fn holidays_follow_the_observed_calendar() {
        // 2027: Washington's Birthday Feb 15, Memorial Day May 31, Labor Day
        // Sep 6; Emancipation Day 2022 fell on a Saturday (observed Fri 15th).
        assert!(is_legal_holiday(d("2027-02-15")));
        assert!(is_legal_holiday(d("2027-05-31")));
        assert!(is_legal_holiday(d("2027-09-06")));
        assert!(is_legal_holiday(d("2027-11-25")), "Thanksgiving");
        assert!(is_legal_holiday(d("2022-04-15")));
        assert!(!is_legal_holiday(d("2022-04-16")), "the Saturday itself");
        // New Year's Day 2028 is a Saturday: observed Friday Dec 31, 2027.
        assert!(is_legal_holiday(d("2027-12-31")));
        assert!(!is_legal_holiday(d("2027-02-16")));
        assert_eq!(next_business_day(d("2027-01-31")), d("2027-02-01"));
        assert_eq!(next_business_day(d("2027-02-01")), d("2027-02-01"));
        // a Saturday then a Monday holiday: two jumps
        assert_eq!(next_business_day(d("2027-02-13")), d("2027-02-16"));
    }
}
