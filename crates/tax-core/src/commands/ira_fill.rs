//! The IRA check the estimate runs: a captured account of unknown type
//! could be a traditional IRA missing from Form 8606 line 6. Ported from
//! the predecessor's `tax pull` IRA fill (`commands/ira_fill.rs`), whose
//! fill itself belongs to the collector.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::CliError;
use serde_json::{json, Value};

use crate::estimate::retirement::IraOwner;
use crate::estimate::scenario::IraAccountDesignation;
use crate::estimate::FilingStatus;
use crate::ira_positions::{self, Account, Component, Derivation};
use crate::positions::{self, Dated, PositionKind};
use crate::store::{Entity, Store};

/// The captures the year's December 31 value reads.
#[derive(Debug, Default)]
pub(super) struct YearEndCaptures {
    /// One per asset provider.
    pub snapshots: Vec<Value>,
    /// Each chosen capture whose file does not read as a position snapshot,
    /// and why (absent, torn, another version, another login's): never
    /// skipped silently, since its IRAs would be missing from the sum.
    pub unreadable: Vec<positions::LeftOut>,
    /// Each unreadable capture, nearer December 31, passed over for a
    /// readable one farther from it ([`ira_positions::passed_over`]), and
    /// why.
    pub passed_over: Vec<positions::LeftOut>,
}

/// The capture per asset provider that the year's December 31 value reads
/// ([`ira_positions::pick`]): the stored dates and this pull's fresh
/// capture are the candidates, and a fresh capture is used in place of a
/// stored file of the same date. The stored captures chosen are read in
/// one batch, in provider order.
pub(super) fn year_end_snapshots(
    store: &Store,
    dated: &Dated,
    fresh: &[&Value],
    year: u16,
) -> Result<YearEndCaptures, CliError> {
    let provider_of = |snap: &Value| {
        snap.get("provider")
            .and_then(Value::as_str)
            .map(String::from)
    };
    let mut providers: BTreeSet<String> = dated.providers().map(String::from).collect();
    providers.extend(fresh.iter().filter_map(|f| provider_of(f)));
    // Per provider, the chosen date and provider, and the fresh capture used
    // in place of the stored file (none: the stored file is read).
    let mut chosen: Vec<(String, String, Option<&Value>)> = Vec::new();
    let mut passed_over: Vec<positions::LeftOut> = Vec::new();
    for provider in &providers {
        // A loan servicer holds no IRA.
        if positions::source_for(provider).is_some_and(|s| s.kind == PositionKind::Debt) {
            continue;
        }
        let fresh_snap = fresh
            .iter()
            .find(|f| provider_of(f).as_deref() == Some(provider.as_str()));
        let fresh_date = fresh_snap
            .and_then(|f| f.get("as_of"))
            .and_then(Value::as_str);
        let mut dates: Vec<String> = dated.dates(provider).to_vec();
        if let Some(d) = fresh_date.filter(|d| !dates.iter().any(|x| x == d)) {
            dates.push(d.to_string());
        }
        // Each capture judged by its figures' date (an offline import is as
        // old as its feed says). A figures' date is never later than its
        // directory's, so only the captures from December 31 on, and the
        // latest before it, are read for theirs; the rest keep their
        // directory's date.
        let year_end = format!("{year}-12-31");
        let latest_before = dates
            .iter()
            .filter(|d| d.as_str() < year_end.as_str())
            .max()
            .cloned();
        let to_read: Vec<(String, String)> = dates
            .iter()
            .filter(|d| d.as_str() >= year_end.as_str() || Some(*d) == latest_before.as_ref())
            .filter(|d| Some(d.as_str()) != fresh_date)
            .map(|d| (d.clone(), provider.clone()))
            .collect();
        let mut figures: BTreeMap<String, String> = BTreeMap::new();
        let mut whys: BTreeMap<String, positions::LeftOutWhy> = BTreeMap::new();
        for ((d, _), snap) in to_read
            .iter()
            .zip(positions::read_snapshots_why(store, &to_read)?)
        {
            match snap {
                Ok(snap) => {
                    figures.insert(d.clone(), positions::data_as_of(&snap));
                }
                Err(why) => {
                    whys.insert(d.clone(), why);
                }
            }
        }
        if let (Some(snap), Some(d)) = (fresh_snap, fresh_date) {
            figures.insert(d.to_string(), positions::data_as_of(snap));
        }
        // A capture read for its figures' date that did not read is a
        // candidate all the same, dated by its directory; one not read keeps
        // its directory's date, which its figures' cannot follow.
        let candidates: Vec<ira_positions::Candidate> = dates
            .iter()
            .map(|d| match figures.get(d) {
                Some(data) => ira_positions::Candidate::read(d, data),
                None if to_read.iter().any(|(r, _)| r == d) => ira_positions::Candidate::unread(d),
                None => ira_positions::Candidate::read(d, d),
            })
            .collect();
        let Some((date, _)) = ira_positions::pick(&candidates, year) else {
            continue;
        };
        for c in ira_positions::passed_over(&candidates, year, date) {
            if let Some(why) = whys.get(&c.dir) {
                passed_over.push(positions::LeftOut {
                    provider: provider.clone(),
                    as_of: c.dir.clone(),
                    why: why.clone(),
                });
            }
        }
        let used = fresh_snap.filter(|_| fresh_date == Some(date)).copied();
        chosen.push((date.to_string(), provider.clone(), used));
    }
    let stored: Vec<(String, String)> = chosen
        .iter()
        .filter(|(_, _, fresh)| fresh.is_none())
        .map(|(date, provider, _)| (date.clone(), provider.clone()))
        .collect();
    let mut read = positions::read_snapshots_why(store, &stored)?.into_iter();
    let mut out = YearEndCaptures {
        passed_over,
        ..YearEndCaptures::default()
    };
    for (date, provider, fresh) in chosen {
        let snap = match fresh {
            Some(f) => Ok(f.clone()),
            None => read
                .next()
                .unwrap_or(Err(positions::LeftOutWhy::NotASnapshot)),
        };
        match snap {
            Ok(snap) => out.snapshots.push(snap),
            Err(why) => out.unreadable.push(positions::LeftOut {
                provider,
                as_of: date,
                why,
            }),
        }
    }
    Ok(out)
}

/// The block's designations, if well-formed.
fn designations(ira: &Value) -> Result<Vec<IraAccountDesignation>, String> {
    match ira.get("accounts") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(node) => serde_json::from_value(node.clone()).map_err(|e| {
            format!(
                "ira.accounts is not a list of `{{ \"provider\", \"account\", \"owner\": \
                 \"taxpayer\"|\"spouse\", \"label\"? }}` ({e}) — no designation was applied"
            )
        }),
    }
}

/// The scenario's filing status, parsed once; `None` when it does not read.
fn filing_status(scenario: &Value) -> Option<FilingStatus> {
    scenario
        .get("filing_status")
        .and_then(Value::as_str)
        .and_then(|s| FilingStatus::parse(s).ok())
}

/// What the derivation reads from the scenario: read one way for the
/// predecessor's fill and the estimate ([`estimate_warning`]), so the two
/// never disagree on how line 6 is read.
struct ScenarioReading {
    /// Its designations — empty without a block or an `accounts` list — or
    /// why they do not read.
    designations: Result<Vec<IraAccountDesignation>, String>,
    /// A married return (joint or separate): two people's IRAs may be
    /// captured. An unreadable status is read as married, the case that
    /// attributes least on its own.
    married: bool,
}

/// The captures a derivation reads and the context it reads them in.
struct Captures<'a> {
    year: u16,
    snapshots: &'a [Value],
    unreadable: &'a [positions::LeftOut],
    passed_over: &'a [positions::LeftOut],
    entities: &'a [Entity],
    today: &'a str,
}

impl ScenarioReading {
    fn of(scenario: &Value) -> Self {
        let ira = scenario.get("ira").filter(|b| b.is_object()).cloned();
        let designations = ira.as_ref().map_or(Ok(Vec::new()), designations);
        let status = filing_status(scenario);
        ScenarioReading {
            designations,
            married: status.is_none_or(|s| matches!(s, FilingStatus::Mfj | FilingStatus::Mfs)),
        }
    }

    /// Derive every person's December 31 value from `captures`. Designations
    /// that do not read are left out; the caller names their error (the fill
    /// refuses both figures, the estimate cannot check).
    fn derive(&self, captures: &Captures) -> Derivation {
        let none = Vec::new();
        ira_positions::derive(&ira_positions::Inputs {
            year: captures.year,
            snapshots: captures.snapshots,
            entities: captures.entities,
            today: captures.today,
            married: self.married,
            designations: self.designations.as_ref().unwrap_or(&none),
            unreadable: captures.unreadable,
            passed_over: captures.passed_over,
        })
    }
}

/// One account of unknown type, as the report and the warning list it.
fn unknown_account(c: &Component, a: &Account) -> Value {
    json!({
        "provider": c.provider,
        "as_of": c.as_of,
        "account": a.account,
        "name": a.name,
        "type": a.account_type,
        "total": a.total.map(|t| t.money()),
    })
}

/// `ira_account_type_unknown`: the captured accounts of unknown type that
/// may hold money, any of which could be a traditional IRA missing from
/// line 6 ([`Derivation::unknown_types`]). `stake` opens the message with
/// what is at stake: the fill names line 6 itself; the estimate names the
/// person whose conversion or distribution the pro-rata rule shares out
/// against it.
fn unknown_type_warning(d: &Derivation, stake: &str) -> Option<Value> {
    let unknown = d.unknown_types();
    if unknown.is_empty() {
        return None;
    }
    let listed: Vec<String> = unknown
        .iter()
        .map(|(c, a)| {
            let held = a
                .total
                .map_or("an unread balance".to_string(), |t| t.money().to_string());
            let kind = a
                .account_type
                .as_deref()
                .map_or("no type".to_string(), |t| format!("type `{t}`"));
            format!(
                "`{}` `{}` ({kind}, {held}, as of {})",
                c.provider,
                a.display(),
                c.as_of
            )
        })
        .collect();
    let lumped = unknown
        .iter()
        .any(|(c, _)| c.feed == ira_positions::AccountFeed::ProductLines);
    let fix = if lumped {
        " A product-line total (m1f's `Invest`) lumps every investment account together: \
         `tax pull --only positions` with an m1f that lists its accounts (m1-cli 0.2.0, \
         `m1f accounts list`) reads each account's own type."
    } else {
        ""
    };
    Some(json!({
        "code": "ira_account_type_unknown",
        "accounts": unknown.iter().map(|(c, a)| unknown_account(c, a)).collect::<Vec<_>>(),
        "message": format!(
            "{stake}, and {} captured account(s) are of a type the provider's IRA rule does not \
             know, so none is counted: {}. If one is a traditional, SEP or SIMPLE IRA (a \
             rollover IRA is a traditional IRA), designate it in `ira.accounts` (`{{ \
             \"provider\", \"account\": <its number, name or type>, \"owner\" }}`) and pull \
             again.{fix}",
            unknown.len(),
            listed.join("; ")
        ),
    }))
}

/// The `tax estimate` side of `ira_account_type_unknown`: for the people
/// whose conversion or distribution meets basis (`owners`, Form 8606's
/// `shares_basis` — where line 6 decides the taxable share), read the same
/// captures the fill would (each provider's earliest on or after December
/// 31, else its latest) and name every account of unknown type that may
/// hold money. The captures are read only then, so an ordinary estimate
/// lists nothing.
///
/// What keeps the check from being whole is `ira_accounts_unchecked`,
/// naming the cause, never a failed estimate: a store that cannot be
/// listed, a chosen capture that does not read as a snapshot (its accounts
/// cannot be looked at), or `ira.accounts` designations that do not parse
/// (a designated account would be listed as unknown, so nothing is listed).
pub(super) fn estimate_warning(
    store: &Store,
    scenario: &Value,
    year: u16,
    today: &str,
    owners: &[IraOwner],
) -> Vec<Value> {
    if owners.is_empty() {
        return Vec::new();
    }
    let who = owners
        .iter()
        .map(|o| format!("{}'s", o.as_str()))
        .collect::<Vec<_>>()
        .join(" and the ");
    let stake = format!(
        "the {who} {year} conversions and distributions are taxed pro rata against Form 8606 \
         line 6, the December 31 value of every traditional, SEP and SIMPLE IRA"
    );
    let unchecked = |why: String| {
        json!({
            "code": "ira_accounts_unchecked",
            "message": format!(
                "{stake}, but the captured accounts could not all be checked for a traditional \
                 IRA missing from it: {why}"
            ),
        })
    };
    let reading = ScenarioReading::of(scenario);
    if let Err(e) = &reading.designations {
        return vec![unchecked(e.clone())];
    }
    type Left = Vec<positions::LeftOut>;
    let read = || -> Result<(Derivation, Left, Left), CliError> {
        let dated = positions::dated(store, None)?;
        let captures = year_end_snapshots(store, &dated, &[], year)?;
        let entities = store.load_entities()?;
        let d = reading.derive(&Captures {
            year,
            snapshots: &captures.snapshots,
            unreadable: &captures.unreadable,
            passed_over: &captures.passed_over,
            entities: &entities,
            today,
        });
        Ok((d, captures.unreadable, captures.passed_over))
    };
    match read() {
        Ok((d, unreadable, passed_over)) => {
            let mut out: Vec<Value> = unknown_type_warning(&d, &stake).into_iter().collect();
            // A capture nearer December 31 than the one read, passed over
            // because it does not read: an account only it holds goes
            // unchecked.
            let left = unreadable.iter().map(|l| (l, "")).chain(
                passed_over
                    .iter()
                    .map(|l| (l, ", nearer December 31 than the one read,")),
            );
            if !unreadable.is_empty() || !passed_over.is_empty() {
                let files: Vec<String> = left
                    .map(|(l, nearer)| {
                        // A lost file is the capture the year's value reads,
                        // so the next pull's "newest" does not replace it.
                        let remedy = match &l.why {
                            positions::LeftOutWhy::Unparsed
                            | positions::LeftOutWhy::NotASnapshot => {
                                "restore the file from a copy if one exists, or state the \
                                 December 31 value by hand (`tax note figure \
                                 ira.<owner>.year_end_value`)"
                                    .to_string()
                            }
                            good => good.remedy(),
                        };
                        format!(
                            "`{}`'s capture of {} (`{}`){nearer} is left out: {} — {remedy}",
                            l.provider,
                            l.as_of,
                            positions::rel(&l.as_of, &l.provider),
                            l.why.reason(),
                        )
                    })
                    .collect();
                out.push(unchecked(files.join("; ")));
            }
            out
        }
        Err(e) => vec![unchecked(format!(
            "the position captures or the entity registry could not be read ({e})"
        ))],
    }
}

#[cfg(test)]
mod tests;
