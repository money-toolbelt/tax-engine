//! The household **facts store** — life events as structured, dated inputs
//! with provenance: a birth, a move between states, a marriage or divorce, a
//! job change, a property placed in service or sold, an account opened or
//! closed. It lives at the data root's `facts.json` (`tax-facts/v1`), beside
//! the entity registry, because an event outlives the tax year it happened
//! in: a birth counts for the Child Tax Credit for seventeen years, a
//! divorce decides the filing status of every later year.
//!
//! Facts are inputs with a trail, like the figure ledger (`tax note figure`)
//! and the decisions ledger (`tax note decide`): each records where it came
//! from (`source`, the same `<kind>:<ref>` as a figure) and when, and a
//! change keeps the version it replaced in `history`. A fact **never changes
//! a scenario figure**. Where a fact implies one, [`implications`] names the
//! figure path, the implied value, the scenario's current value and the
//! exact `tax note figure … --source fact:<id>` command that records it — a
//! figure written that way carries the fact as its source, which is the
//! link back. The engine (`tax estimate`) and the checklist read the same
//! [`implications`]; nothing else derives them.

use std::collections::BTreeMap;

use crate::{dates, error::CliError};
use serde::{Deserialize, Serialize};

use crate::core::time::{days_from_civil, days_in_year, iso_days, iso_from_days};
use crate::decisions;
use crate::due_dates::{self, DueTable};
use crate::estimate::scenario::{is_decision_id, Scenario, SourceEntry, SourceKind, SourceRef};
use crate::estimate::FilingStatus;
use crate::store::{norm, slug, Entity, EntityStatus, Store};

pub const FACTS_SCHEMA: &str = "tax-facts/v1";
/// The store, at the root beside `entities.json`: facts are household-level
/// and span years, so no year folder owns them.
pub const FACTS_FILE: &str = "facts.json";

/// Days a birth opens for the health plan's special enrollment — the
/// HIPAA minimum (29 CFR 2590.701-6(b)) — and the window most cafeteria
/// plans give for a Dependent Care FSA election change after one. The plan
/// document can be longer; never shorter for the special enrollment.
pub const BIRTH_WINDOW_DAYS: i64 = 30;

/// The birth years the Trump account pilot contribution covers: born after
/// December 31, 2024 and before January 1, 2029 (IRC § 6434(c)(1)). Set by the
/// statute, not by a tax year.
const TRUMP_PILOT_BIRTH_YEARS: std::ops::RangeInclusive<u16> = 2025..=2028;

/// The kinds of life event the store records.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum FactKind {
    /// A child born (a dependent added). `--subject` names the child.
    Birth,
    /// A change of domicile between states. `--from`/`--to` are state codes.
    Move,
    Marriage,
    Divorce,
    /// A new employer. `--from`/`--to` name the employers.
    JobChange,
    /// A property placed in service as a rental. `--subject` names it.
    PropertyInService,
    /// A property sold. `--subject` names it.
    PropertySold,
    /// A rental's tenancy ends with no tenant to follow: no rent after the
    /// date. `--subject` names the property. The estimate's rental
    /// projection stops the rent there; without one it assumes the rent
    /// continues.
    LeaseEnd,
    /// An account opened. `--subject` is its registry entity id or name.
    AccountOpened,
    /// An account closed. `--subject` is its registry entity id or name.
    AccountClosed,
    /// A § 529 account's designated beneficiary from the date on.
    /// `--subject` is the plan's registry entity id or name, `--to` the
    /// beneficiary, `--from` the one it replaced (absent for the designation
    /// the account opened with). A person is `taxpayer`, `spouse`, a birth
    /// fact's subject, or any other label. The gift ledger (`crate::gifts`)
    /// reads who each contribution was a gift to, and a change to a lower
    /// generation is itself a gift (§ 529(c)(5)(B)).
    Beneficiary,
}

impl FactKind {
    pub const ALL: [FactKind; 11] = [
        FactKind::Birth,
        FactKind::Move,
        FactKind::Marriage,
        FactKind::Divorce,
        FactKind::JobChange,
        FactKind::PropertyInService,
        FactKind::PropertySold,
        FactKind::LeaseEnd,
        FactKind::AccountOpened,
        FactKind::AccountClosed,
        FactKind::Beneficiary,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            FactKind::Birth => "birth",
            FactKind::Move => "move",
            FactKind::Marriage => "marriage",
            FactKind::Divorce => "divorce",
            FactKind::JobChange => "job-change",
            FactKind::PropertyInService => "property-in-service",
            FactKind::PropertySold => "property-sold",
            FactKind::LeaseEnd => "lease-end",
            FactKind::AccountOpened => "account-opened",
            FactKind::AccountClosed => "account-closed",
            FactKind::Beneficiary => "beneficiary",
        }
    }

    fn needs_subject(self) -> bool {
        matches!(
            self,
            FactKind::Birth
                | FactKind::PropertyInService
                | FactKind::PropertySold
                | FactKind::LeaseEnd
                | FactKind::AccountOpened
                | FactKind::AccountClosed
                | FactKind::Beneficiary
        )
    }

    fn takes_from_to(self) -> bool {
        matches!(
            self,
            FactKind::Move | FactKind::JobChange | FactKind::Beneficiary
        )
    }
}

/// Where a new dependent's Social Security number stands. The CTC needs
/// one issued by the return's due date (§ 24(h)(7)).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum SsnStatus {
    Pending,
    Received,
}

impl SsnStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            SsnStatus::Pending => "pending",
            SsnStatus::Received => "received",
        }
    }
}

/// What became of a birth's Trump account pilot election (Form 4547, line 7).
/// Unset means no election is recorded, and the implication stays open.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum PilotElection {
    /// Form 4547 went in with the pilot box checked.
    Elected,
    /// Not elected: the child is not eligible, or the owner passed on it.
    Declined,
}

impl PilotElection {
    pub fn as_str(self) -> &'static str {
        match self {
            PilotElection::Elected => "elected",
            PilotElection::Declined => "declined",
        }
    }
}

/// One fact in the store. `deny_unknown_fields` sits on this outer struct so
/// a typo'd key is rejected through the flatten (the `Decision` layout).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Fact {
    /// Unique slug (`[a-z0-9-]`) — the handle `show`, `update` and a
    /// figure's `--source fact:<id>` use.
    pub id: String,
    #[serde(flatten)]
    pub body: FactBody,
    /// Every version this one superseded, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<FactBody>,
}

/// Everything about a fact except its identity — the versioned unit.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FactBody {
    pub kind: FactKind,
    /// ISO date the event took effect. For a move, the first day of
    /// residence in the new state.
    pub date: String,
    /// Who or what: the child, the property, the account (an entity id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// A move's former state code; a job change's former employer; a 529
    /// beneficiary's predecessor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// A move's new state code; a job change's new employer; a 529's
    /// beneficiary from the date on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// A birth's SSN status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssn: Option<SsnStatus>,
    /// A birth's Trump account pilot election, once one is recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trump_pilot: Option<PilotElection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Where the fact came from — a document, a CLI read, the owner's word.
    /// Never `fact:` (a fact is not its own evidence).
    pub source: SourceRef,
    /// ISO date this version was recorded.
    pub recorded_on: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

impl FactBody {
    /// The fact's tax year: the year its date falls in.
    pub fn year(&self) -> u16 {
        self.date
            .get(..4)
            .and_then(|y| y.parse().ok())
            .unwrap_or_default()
    }

    /// The one-line description shared by the text views and the notes.
    pub fn describe(&self) -> String {
        let mut line = format!("{} on {}", self.kind.as_str(), self.date);
        if let Some(s) = &self.subject {
            line.push_str(&format!(" — {s}"));
        }
        match (&self.from, &self.to) {
            (Some(f), Some(t)) => line.push_str(&format!(" ({f} → {t})")),
            (Some(f), None) => line.push_str(&format!(" (from {f})")),
            (None, Some(t)) => line.push_str(&format!(" (to {t})")),
            (None, None) => {}
        }
        if let Some(ssn) = self.ssn {
            line.push_str(&format!(" [SSN {}]", ssn.as_str()));
        }
        if let Some(pilot) = self.trump_pilot {
            line.push_str(&format!(" [Trump pilot {}]", pilot.as_str()));
        }
        line
    }

    /// Content checks, and canonical spellings: the date zero-padded, a
    /// state code upper-cased. Each error names the field.
    pub fn normalize(&mut self) -> Result<(), String> {
        self.date = iso_date(&self.date)
            .ok_or_else(|| format!("date `{}` is not an ISO date (YYYY-MM-DD)", self.date))?;
        self.recorded_on = iso_date(&self.recorded_on).ok_or_else(|| {
            format!(
                "recorded_on `{}` is not an ISO date (YYYY-MM-DD)",
                self.recorded_on
            )
        })?;
        for (field, value) in [
            ("subject", &mut self.subject),
            ("from", &mut self.from),
            ("to", &mut self.to),
            ("note", &mut self.note),
            ("session", &mut self.session),
        ] {
            if let Some(v) = value {
                *v = v.trim().to_string();
                if v.is_empty() {
                    return Err(format!("{field} must not be empty when given"));
                }
            }
        }
        if self.source.kind == SourceKind::Fact {
            return Err("source cannot be `fact:` — a fact needs outside evidence \
                        (document, cli, owner or computed)"
                .into());
        }
        if self.source.reference.trim().is_empty() {
            return Err("source needs a reference after the kind".into());
        }
        let kind = self.kind.as_str();
        if self.kind.needs_subject() && self.subject.is_none() {
            return Err(format!("a {kind} fact needs a subject (--subject)"));
        }
        if !self.kind.takes_from_to() && (self.from.is_some() || self.to.is_some()) {
            return Err(format!(
                "--from/--to belong to a move, a job change or a beneficiary, not a {kind}"
            ));
        }
        if self.ssn.is_some() && self.kind != FactKind::Birth {
            return Err(format!("--ssn belongs to a birth, not a {kind}"));
        }
        if self.trump_pilot.is_some() && self.kind != FactKind::Birth {
            return Err(format!("--trump-pilot belongs to a birth, not a {kind}"));
        }
        match self.kind {
            FactKind::Birth if self.ssn.is_none() => self.ssn = Some(SsnStatus::Pending),
            FactKind::Move => {
                let (Some(from), Some(to)) = (&mut self.from, &mut self.to) else {
                    return Err("a move needs --from and --to (two-letter state codes)".into());
                };
                for code in [&mut *from, &mut *to] {
                    *code = code.to_ascii_uppercase();
                    if !STATE_CODES.contains(&code.as_str()) {
                        return Err(format!(
                            "`{code}` is not a US state code (two letters, e.g. MA)"
                        ));
                    }
                }
                if from == to {
                    return Err(format!(
                        "a move needs two different states (got {from} twice)"
                    ));
                }
            }
            FactKind::JobChange if self.from.is_none() && self.to.is_none() => {
                return Err("a job change needs --from and/or --to (the employers)".into());
            }
            FactKind::Beneficiary => {
                let Some(to) = &self.to else {
                    return Err(
                        "a beneficiary fact needs --to (the beneficiary from the date \
                                on; --from the one it replaced, on a change)"
                            .into(),
                    );
                };
                if self.from.as_ref() == Some(to) {
                    return Err(format!(
                        "a change of beneficiary needs two different people (got {to} twice)"
                    ));
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl Fact {
    /// Normalize the live version and check the id and every history entry.
    pub fn normalize(&mut self) -> Result<(), String> {
        if !is_fact_id(&self.id) {
            return Err(format!(
                "`{}` is not a fact id (a slug: lowercase letters, digits, `-`)",
                self.id
            ));
        }
        self.body.normalize()?;
        for (i, old) in self.history.iter_mut().enumerate() {
            old.normalize().map_err(|e| format!("history.{i}: {e}"))?;
        }
        Ok(())
    }
}

/// A fact id has the decision ids' spelling: a slug.
pub fn is_fact_id(id: &str) -> bool {
    is_decision_id(id)
}

/// The default id: kind and subject slugified, then the date —
/// `birth-child-a-2026-11-15`, `move-2026-03-01`.
pub fn derive_id(kind: FactKind, subject: Option<&str>, date: &str) -> String {
    let topic = match subject {
        Some(s) => format!("{} {s}", kind.as_str()),
        None => kind.as_str().to_string(),
    };
    decisions::derive_id(&topic, date)
}

fn iso_date(raw: &str) -> Option<String> {
    let iso = dates::fmt_iso(dates::parse_iso(raw.trim()).ok()?);
    // parse_iso checks the shape, not the calendar.
    iso_days(&iso)?;
    Some(iso)
}

/// The 50 states and DC.
const STATE_CODES: [&str; 51] = [
    "AL", "AK", "AZ", "AR", "CA", "CO", "CT", "DE", "DC", "FL", "GA", "HI", "ID", "IL", "IN", "IA",
    "KS", "KY", "LA", "ME", "MD", "MA", "MI", "MN", "MS", "MO", "MT", "NE", "NV", "NH", "NJ", "NM",
    "NY", "NC", "ND", "OH", "OK", "OR", "PA", "RI", "SC", "SD", "TN", "TX", "UT", "VT", "VA", "WA",
    "WV", "WI", "WY",
];

/// States with no broad individual income tax on wages, tax year 2026:
/// AK, FL, NV, SD, TX, WY have none; NH's interest-and-dividends tax ended
/// after 2024; TN's Hall tax ended after 2020; WA taxes long-term capital
/// gains only (RCW 82.87). Re-check each year (AGENTS.md "Yearly-update
/// discipline").
const NO_WAGE_TAX_STATES: [&str; 9] = ["AK", "FL", "NV", "NH", "SD", "TN", "TX", "WA", "WY"];

/// Is `code` one of the 50 states or DC (upper-case two-letter code)?
pub fn is_state_code(code: &str) -> bool {
    STATE_CODES.contains(&code)
}

/// Does `state` (a two-letter code) tax wages?
pub fn taxes_wages(state: &str) -> bool {
    !NO_WAGE_TAX_STATES.contains(&state)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FactsFile {
    schema: String,
    #[serde(default)]
    facts: Vec<Fact>,
}

/// Every fact, oldest first. A missing file reads as none; a corrupt one,
/// or one entry that fails its checks, is an error naming the file — the
/// store holds the owner's evidence, so it is never silently thinned.
pub fn load(store: &Store) -> Result<Vec<Fact>, CliError> {
    let shown = store.backend().display_path(FACTS_FILE);
    let Some(raw) = store.backend().read_file(FACTS_FILE)? else {
        return Ok(Vec::new());
    };
    let file: FactsFile = serde_json::from_str(&raw)
        .map_err(|e| CliError::Other(format!("{shown} is corrupt: {e}")))?;
    if file.schema != FACTS_SCHEMA {
        return Err(CliError::Other(format!(
            "{shown} declares schema `{}`, expected `{FACTS_SCHEMA}`",
            file.schema
        )));
    }
    let mut facts = file.facts;
    for (i, fact) in facts.iter_mut().enumerate() {
        fact.normalize()
            .map_err(|e| CliError::Other(format!("{shown}: facts[{i}] (`{}`): {e}", fact.id)))?;
    }
    for (i, fact) in facts.iter().enumerate() {
        if facts[..i].iter().any(|f| f.id == fact.id) {
            return Err(CliError::Other(format!(
                "{shown}: fact id `{}` appears twice",
                fact.id
            )));
        }
    }
    Ok(facts)
}

/// Tests only: write the store, sorted by date then id. Writing facts is
/// the collector's and the portal's.
#[cfg(test)]
pub fn save(store: &Store, mut facts: Vec<Fact>) -> Result<(), CliError> {
    facts.sort_by(|a, b| (&a.body.date, &a.id).cmp(&(&b.body.date, &b.id)));
    let file = FactsFile {
        schema: FACTS_SCHEMA.into(),
        facts,
    };
    let body = serde_json::to_string_pretty(&file)
        .map_err(|e| CliError::Other(format!("serializing facts: {e}")))?;
    store.backend().write_file(FACTS_FILE, &(body + "\n"))
}

/// The "known ids" tail for an error about an unknown fact id.
pub fn known_ids(facts: &[Fact]) -> String {
    if facts.is_empty() {
        "(none)".into()
    } else {
        facts
            .iter()
            .map(|f| f.id.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// What an implication asks for.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ImplKind {
    /// A scenario figure the fact implies, with the `tax note figure`
    /// command that records it.
    Figure,
    /// Something to do by a date (the checklist shows it).
    Task,
    /// A deadline window the event opened (the checklist shows it).
    Window,
    /// A scenario field that is not a figure, checked against the fact.
    Review,
    /// A consequence to know; nothing to check.
    Info,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ImplState {
    /// Satisfied: the scenario agrees, the task is done.
    Ok,
    /// Needs action.
    Open,
    /// A task past its due date and not done.
    Overdue,
    /// A window that has closed.
    Closed,
    /// Informational.
    Info,
}

/// One consequence of a fact for a tax year. Its wire shape (every DTO
/// that carries one) adds `needs_action`, the typed predicate's answer, so
/// no consumer derives it from the `state` spelling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Implication {
    /// The fact it follows from (for a count over several facts, the newest).
    pub fact: String,
    /// Stable machine code (`dependents-ctc`, `ssn-before-filing`, …).
    pub code: &'static str,
    pub kind: ImplKind,
    pub state: ImplState,
    pub message: String,
    /// The scenario path it concerns (a figure path for `figure`).
    pub path: Option<String>,
    pub implied: Option<String>,
    pub current: Option<String>,
    /// ISO due date (a task) or closing date (a window).
    pub due: Option<String>,
    /// Days from `as_of` to `due`; negative once past.
    pub days_left: Option<i64>,
    /// The command that acts on it, when one does.
    pub command: Option<String>,
    pub cite: Option<&'static str>,
}

impl Serialize for Implication {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Wire<'a> {
            fact: &'a str,
            code: &'static str,
            kind: ImplKind,
            state: ImplState,
            needs_action: bool,
            message: &'a str,
            path: &'a Option<String>,
            implied: &'a Option<String>,
            current: &'a Option<String>,
            due: &'a Option<String>,
            days_left: Option<i64>,
            command: &'a Option<String>,
            cite: Option<&'static str>,
        }
        // Exhaustive (no `..`): a new field fails to compile until it is
        // mapped onto the wire, instead of silently missing from every DTO.
        let Implication {
            fact,
            code,
            kind,
            state,
            message,
            path,
            implied,
            current,
            due,
            days_left,
            command,
            cite,
        } = self;
        Wire {
            fact,
            code,
            kind: *kind,
            state: *state,
            needs_action: self.needs_action(),
            message,
            path,
            implied,
            current,
            due,
            days_left: *days_left,
            command,
            cite: *cite,
        }
        .serialize(s)
    }
}

impl Implication {
    fn new(
        fact: &str,
        code: &'static str,
        kind: ImplKind,
        state: ImplState,
        message: String,
    ) -> Self {
        Implication {
            fact: fact.to_string(),
            code,
            kind,
            state,
            message,
            path: None,
            implied: None,
            current: None,
            due: None,
            days_left: None,
            command: None,
            cite: None,
        }
    }

    fn due(mut self, due: Option<String>, as_of: &str) -> Self {
        self.days_left = match (due.as_deref().and_then(iso_days), iso_days(as_of)) {
            (Some(d), Some(t)) => Some(d - t),
            _ => None,
        };
        self.due = due;
        self
    }

    fn cite(mut self, cite: &'static str) -> Self {
        self.cite = Some(cite);
        self
    }

    fn command(mut self, command: String) -> Self {
        self.command = Some(command);
        self
    }

    /// Shown on the checklist: anything with a date to meet.
    pub fn is_dated(&self) -> bool {
        self.due.is_some()
            && matches!(
                self.kind,
                ImplKind::Task | ImplKind::Window | ImplKind::Info
            )
    }

    /// Shown with the estimate: what the scenario should say.
    pub fn concerns_scenario(&self) -> bool {
        matches!(self.kind, ImplKind::Figure | ImplKind::Review)
    }

    pub fn needs_action(&self) -> bool {
        matches!(self.state, ImplState::Open | ImplState::Overdue)
    }
}

/// Everything implications are judged against.
pub struct Context<'a> {
    pub year: u16,
    pub as_of: &'a str,
    /// The year's scenario, when there is one.
    pub scenario: Option<&'a Scenario>,
    /// The entity registry; `None` when it could not be read, and then the
    /// implications that judge against it (a W-2 from each employer, an
    /// opened or closed account) are left out rather than judged against
    /// an empty registry.
    pub entities: Option<&'a [Entity]>,
    pub table: &'a DueTable,
}

/// The individual return's due date for `year`: April 15 of the next year,
/// rolled past weekends and legal holidays (§§ 6072(a), 7503).
pub fn return_due(year: u16) -> String {
    let day = days_from_civil(i64::from(year) + 1, 4, 15);
    iso_from_days(due_dates::next_business_day(day)).unwrap_or_default()
}

/// Every consequence the store's facts have for `ctx.year`, in fact order.
/// Pure: the caller loads the facts, the scenario and the registry.
pub fn implications(facts: &[Fact], ctx: &Context) -> Vec<Implication> {
    let mut sorted: Vec<&Fact> = facts.iter().collect();
    sorted.sort_by(|a, b| (&a.body.date, &a.id).cmp(&(&b.body.date, &b.id)));
    let mut out = Vec::new();
    births(&sorted, ctx, &mut out);
    marital_status(&sorted, ctx, &mut out);
    for fact in &sorted {
        // No catch-all: a new kind must say here what it implies.
        let this_year = fact.body.year() == ctx.year;
        match fact.body.kind {
            // Span years; derived over all facts above.
            FactKind::Birth | FactKind::Marriage | FactKind::Divorce => {}
            // Spans the closing year and the next.
            FactKind::AccountClosed => closed(fact, ctx, &mut out),
            FactKind::Move if this_year => moved(fact, ctx, &mut out),
            FactKind::JobChange if this_year => job_change(fact, ctx, &mut out),
            FactKind::PropertyInService if this_year => in_service(fact, ctx, &mut out),
            FactKind::PropertySold if this_year => sold(fact, ctx, &mut out),
            FactKind::LeaseEnd if this_year => lease_end(fact, &mut out),
            FactKind::AccountOpened if this_year => opened(fact, ctx, &mut out),
            FactKind::Beneficiary if this_year => beneficiary(fact, &sorted, ctx, &mut out),
            FactKind::Move
            | FactKind::JobChange
            | FactKind::PropertyInService
            | FactKind::PropertySold
            | FactKind::LeaseEnd
            | FactKind::AccountOpened
            | FactKind::Beneficiary => {}
        }
    }
    out
}

/// The household's adults, by the role a beneficiary or a donor names
/// them with: one generation.
pub const HOUSEHOLD_ADULTS: [&str; 2] = ["taxpayer", "spouse"];

/// Where a person sits against another for § 529(c)(5)(B), by the facts
/// tax-cli holds: the household's adults are one generation and the
/// children their birth facts name the next (§ 2651(b)(1)). Anyone else
/// is unplaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Generation {
    /// The new beneficiary is a generation below the old one: the change
    /// is a gift (§ 529(c)(5)(B)).
    Lower,
    /// The same generation, both the household's: no gift.
    Same,
    /// tax-cli cannot place one of them.
    Unplaced,
}

/// The generation of `to` against `from` (`children` are the household's
/// birth-fact subjects).
pub fn generation(from: &str, to: &str, children: &[&str]) -> Generation {
    let adult = |p: &str| HOUSEHOLD_ADULTS.contains(&p);
    let child = |p: &str| children.iter().any(|c| norm(c) == norm(p));
    match (adult(from), child(from), adult(to), child(to)) {
        (true, _, _, true) => Generation::Lower,
        (true, _, true, _) | (_, true, _, true) => Generation::Same,
        _ => Generation::Unplaced,
    }
}

/// The household's children, by their birth facts' subjects.
pub fn children(facts: &[&Fact]) -> Vec<String> {
    facts
        .iter()
        .filter(|f| f.body.kind == FactKind::Birth)
        .filter_map(|f| f.body.subject.clone())
        .collect()
}

/// A change of a 529's beneficiary in the year: when the new beneficiary
/// is a generation below the old, the change is a gift of the account's
/// value on the date from the old beneficiary to the new (§ 529(c)(5)(B);
/// Prop. Treas. Reg. § 1.529-5(b)(3)(ii), which names the old beneficiary
/// the donor). The value is the gift ledger's to record (`tax gifts add
/// --fact`), and its Form 709 date is the year's return date (§ 6075(b)).
/// The designation an account opened with (no `--from`) implies nothing.
fn beneficiary(fact: &Fact, all: &[&Fact], ctx: &Context, out: &mut Vec<Implication>) {
    let (Some(from), Some(to)) = (&fact.body.from, &fact.body.to) else {
        return;
    };
    let plan = fact.body.subject.as_deref().unwrap_or("the plan");
    let kids = children(all);
    let kids: Vec<&str> = kids.iter().map(String::as_str).collect();
    let (code, message, cite) = match generation(from, to, &kids) {
        Generation::Lower => (
            "gift-beneficiary-change",
            format!(
                "{plan}'s beneficiary changed from {from} to {to}, a generation below: a gift of \
                the account's value on {} from {from} to {to}, a present interest that counts \
                against the {} annual exclusion (five-year spreading available). Record the \
                value with `tax gifts add --fact {} --amount <value> --source <kind>:<ref>`; \
                `tax gifts --year {}` totals it",
                fact.body.date, ctx.year, fact.id, ctx.year
            ),
            "§ 529(c)(5)(B); Prop. Treas. Reg. § 1.529-5(b)(3)(ii)",
        ),
        Generation::Same => (
            "beneficiary-change-no-gift",
            format!(
                "{plan}'s beneficiary changed from {from} to {to}, the same generation and a \
                member of the family: no gift and no tax"
            ),
            "§ 529(c)(3)(C)(ii), (c)(5)(B)",
        ),
        Generation::Unplaced => (
            "beneficiary-change-generation",
            format!(
                "{plan}'s beneficiary changed from {from} to {to}, and tax-cli cannot place \
                their generations (it knows the household's adults and its children's birth \
                facts). If {to} is a generation below {from} (§ 2651), the change is a gift of \
                the account's value: record it with `tax gifts add --fact {} --amount <value> \
                --source <kind>:<ref>`",
                fact.id
            ),
            "§ 529(c)(5)(B); § 2651",
        ),
    };
    let mut i =
        Implication::new(&fact.id, code, ImplKind::Info, ImplState::Info, message).cite(cite);
    if code != "beneficiary-change-no-gift" {
        i = i
            .due(Some(return_due(ctx.year)), ctx.as_of)
            .command(format!("tax gifts --year {}", ctx.year));
    }
    out.push(i);
}

/// Quote a command argument for a POSIX shell when it needs it.
fn q(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._:/-+,=@".contains(c))
    {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
}

fn figure_command(year: u16, path: &str, value: &str, fact: &str, why: &str) -> String {
    format!(
        "tax note figure {path} --year {year} --value {value} --source fact:{fact} --why {}",
        q(why)
    )
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn add_days(date: &str, days: i64) -> Option<String> {
    iso_from_days(iso_days(date)? + days)
}

/// Form 2441's qualifying persons: the recorded children under 13 at some
/// time in the year (§ 21(b)(1)(A)), judged only when the scenario records
/// care expenses or benefits — the count sets the $3,000 / $6,000 limit.
fn care_persons(births: &[&Fact], ctx: &Context, out: &mut Vec<Implication>) {
    let y = ctx.year;
    let Some(s) = ctx.scenario else {
        return;
    };
    let figures = s.effective_figures();
    let c = &figures.credits;
    if !(c.dependent_care_paid.is_positive() || c.dependent_care_fsa.is_positive()) {
        return;
    }
    let under_13: Vec<&Fact> = births
        .iter()
        .copied()
        .filter(|f| f.body.year() <= y && f.body.year() + 13 >= y)
        .collect();
    let Some(newest) = under_13.last() else {
        return;
    };
    let n = under_13.len();
    let ids: Vec<&str> = under_13.iter().map(|f| f.id.as_str()).collect();
    let path = match &s.filing_split {
        Some(_) if s.figures.is_empty() => {
            "filing_split.spouse_a.credits.dependent_care_qualifying_persons"
        }
        _ => "credits.dependent_care_qualifying_persons",
    };
    let current = c.dependent_care_qualifying_persons;
    let satisfied = current as usize >= n;
    let message = format!(
        "{} under 13 during {y} ({}) — each a qualifying person for the dependent care \
         credit; the scenario counts {current}",
        plural(n, "child", "children"),
        ids.join(", ")
    );
    let why = format!(
        "{} under 13 during {y} per recorded facts {}",
        plural(n, "qualifying person", "qualifying persons"),
        ids.join(", ")
    );
    let mut imp = Implication::new(
        &newest.id,
        "dependent-care-qualifying-persons",
        ImplKind::Figure,
        if satisfied {
            ImplState::Ok
        } else {
            ImplState::Open
        },
        message,
    )
    .cite("IRC § 21(b)(1)(A)");
    imp.path = Some(path.into());
    imp.implied = Some(n.to_string());
    imp.current = Some(current.to_string());
    if !satisfied {
        imp = imp.command(figure_command(y, path, &n.to_string(), &newest.id, &why));
    }
    out.push(imp);
}

fn births(facts: &[&Fact], ctx: &Context, out: &mut Vec<Implication>) {
    let y = ctx.year;
    // Under 17 at the end of the year (§ 24(c)(1)): born in the year or
    // one of the sixteen before it.
    let qualifying: Vec<&Fact> = facts
        .iter()
        .copied()
        .filter(|f| f.body.kind == FactKind::Birth)
        .filter(|f| f.body.year() <= y && f.body.year() + 16 >= y)
        .collect();
    let Some(newest) = qualifying.last() else {
        return;
    };
    let n = qualifying.len();
    let ids: Vec<&str> = qualifying.iter().map(|f| f.id.as_str()).collect();
    // On a split-only scenario the household's count is the two spouses'
    // sum, and the child is claimed on one side: name that path.
    let (path, current) = match ctx.scenario {
        Some(s) => {
            let path = match &s.filing_split {
                Some(_) if s.figures.is_empty() => "filing_split.spouse_a.dependents_ctc",
                _ => "dependents_ctc",
            };
            (path, Some(s.effective_figures().dependents_ctc))
        }
        None => ("dependents_ctc", None),
    };
    let why = format!(
        "{} under 17 at the end of {y} per recorded facts {}",
        plural(n, "qualifying child", "qualifying children"),
        ids.join(", ")
    );
    let satisfied = current.is_some_and(|c| c as usize >= n);
    let mut message = format!(
        "{} under 17 at the end of {y} ({}) — each meets the Child Tax Credit age test",
        plural(n, "child", "children"),
        ids.join(", ")
    );
    match current {
        Some(c) if satisfied => message.push_str(&format!("; the scenario counts {c}")),
        Some(c) => message.push_str(&format!("; the scenario counts only {c}")),
        None => message.push_str(&format!("; there is no {y} scenario to compare")),
    }
    if path.starts_with("filing_split") {
        message.push_str(" (on the claiming spouse's side: spouse_a or spouse_b)");
    }
    let mut imp = Implication::new(
        &newest.id,
        "dependents-ctc",
        ImplKind::Figure,
        if satisfied {
            ImplState::Ok
        } else {
            ImplState::Open
        },
        message,
    )
    .cite("IRC § 24(c)");
    imp.path = Some(path.into());
    imp.implied = Some(n.to_string());
    imp.current = current.map(|c| c.to_string());
    if !satisfied {
        imp = imp.command(figure_command(y, path, &n.to_string(), &newest.id, &why));
    }
    out.push(imp);
    care_persons(&qualifying, ctx, out);

    let due = return_due(y);
    for f in &qualifying {
        let who = f.body.subject.as_deref().unwrap_or("the child");
        let pending = f.body.ssn != Some(SsnStatus::Received);
        if !pending && f.body.year() != y {
            continue;
        }
        let state = if !pending {
            ImplState::Ok
        } else if iso_days(ctx.as_of) > iso_days(&due) {
            ImplState::Overdue
        } else {
            ImplState::Open
        };
        let message = if pending {
            format!(
                "SSN for {who} is pending — the Child Tax Credit needs one issued by the \
                 {y} return's due date; file after it arrives (or extend)"
            )
        } else {
            format!("SSN for {who} received")
        };
        let mut imp = Implication::new(&f.id, "ssn-before-filing", ImplKind::Task, state, message)
            .due(Some(due.clone()), ctx.as_of)
            .cite("IRC § 24(h)(7)");
        if pending {
            imp = imp.command(format!(
                "tax facts update {} --ssn received --source <kind>:<ref>",
                f.id
            ));
        }
        out.push(imp);
    }

    for f in &qualifying {
        trump_pilot(f, y, out);
    }

    for f in qualifying.iter().filter(|f| f.body.year() == y) {
        let who = f.body.subject.as_deref().unwrap_or("the child");
        let closes = add_days(&f.body.date, BIRTH_WINDOW_DAYS);
        let state = match (closes.as_deref().and_then(iso_days), iso_days(ctx.as_of)) {
            (Some(c), Some(t)) if t > c => ImplState::Closed,
            _ => ImplState::Open,
        };
        out.push(
            Implication::new(
                &f.id,
                "health-plan-special-enrollment",
                ImplKind::Window,
                state,
                format!(
                    "add {who} to the health plan: special enrollment runs at least \
                     {BIRTH_WINDOW_DAYS} days from the birth, coverage back to the birth date"
                ),
            )
            .due(closes.clone(), ctx.as_of)
            .cite("29 CFR 2590.701-6(b)"),
        );
        out.push(
            Implication::new(
                &f.id,
                "dependent-care-fsa-window",
                ImplKind::Window,
                state,
                format!(
                    "Dependent Care FSA: a birth is a change in status that allows a mid-year \
                     election change; plans commonly allow {BIRTH_WINDOW_DAYS} days — check \
                     the plan's own window. For a married employee the exclusion is capped at \
                     the lesser spouse's earned income, so with a non-working spouse it is \
                     usually worth nothing, unless that spouse is a full-time student or unable \
                     to care for themselves (then deemed to earn $250 a month, $500 with two or \
                     more qualifying persons)"
                ),
            )
            .due(closes, ctx.as_of)
            .cite("Treas. Reg. § 1.125-4(c); IRC §§ 129(b), 21(d)(2)"),
        );
        if let Some(s) = ctx.scenario {
            if s.figures.hsa_coverage == crate::estimate::scenario::HsaCoverage::SelfOnly {
                let mut imp = Implication::new(
                    &f.id,
                    "hsa-coverage-tier",
                    ImplKind::Review,
                    ImplState::Open,
                    "a child on the HDHP makes the coverage family: the HSA limit rises to \
                     the family limit for the months covered; the scenario's hsa_coverage \
                     is self_only"
                        .into(),
                )
                .cite("IRC § 223(b)(2)");
                imp.path = Some("hsa_coverage".into());
                imp.implied = Some("family".into());
                imp.current = Some("self_only".into());
                out.push(imp);
            }
        }
    }
}

/// The Trump account pilot election for one counted birth. Form 4547 "can be
/// filed at any time", so the item carries no `due`, and an unrecorded election
/// stays open in every year the child counts. A recorded one shows in the birth
/// year and asks nothing after it.
fn trump_pilot(f: &Fact, year: u16, out: &mut Vec<Implication>) {
    if !TRUMP_PILOT_BIRTH_YEARS.contains(&f.body.year()) {
        return;
    }
    let recorded = f.body.trump_pilot;
    if recorded.is_some() && f.body.year() != year {
        return;
    }
    let who = f.body.subject.as_deref().unwrap_or("the child");
    let message = match recorded {
        Some(PilotElection::Elected) => format!(
            "Trump account pilot for {who}: Form 4547 is recorded as filed with the pilot box \
             checked; the Treasury then sends the steps to activate the account, and the \
             $1,000 follows once it is open"
        ),
        Some(PilotElection::Declined) => format!(
            "Trump account pilot for {who}: recorded as not elected; Form 4547 can still be \
             filed at any time if that changes"
        ),
        None => format!(
            "{who} can get the $1,000 Trump account pilot contribution from the U.S. Treasury. \
             Form 4547 makes the election, at any time: with the e-filed return (the IRS calls \
             that fastest), by mail, or online if trumpaccounts.gov offers it. It needs an SSN \
             issued before the election and a U.S. citizen child you expect to be your \
             qualifying child for that year. Check the pilot box (line 7): opening the account \
             alone does not bring the deposit. The instructions state no parent income limit.{}",
            if f.body.ssn == Some(SsnStatus::Received) {
                ""
            } else {
                " The SSN is still pending, so the election waits for it."
            }
        ),
    };
    let state = if recorded.is_some() {
        ImplState::Ok
    } else {
        ImplState::Open
    };
    let mut imp = Implication::new(&f.id, "trump-account-pilot", ImplKind::Task, state, message)
        .cite("IRC §§ 530A, 6434; https://www.irs.gov/instructions/i4547");
    if recorded.is_none() {
        imp = imp.command(format!(
            "tax facts update {} --trump-pilot elected --source <kind>:<ref>",
            f.id
        ));
    }
    out.push(imp);
}

fn marital_status(facts: &[&Fact], ctx: &Context, out: &mut Vec<Implication>) {
    let y = ctx.year;
    // Status is determined on the last day of the year (§ 7703(a)(1)): the
    // latest marriage or divorce on or before December 31 decides it.
    let Some(last) = facts.iter().rfind(|f| {
        matches!(f.body.kind, FactKind::Marriage | FactKind::Divorce) && f.body.year() <= y
    }) else {
        return;
    };
    let married = last.body.kind == FactKind::Marriage;
    let current = ctx.scenario.map(|s| s.filing_status);
    let fits = |fs: FilingStatus| matches!(fs, FilingStatus::Mfj | FilingStatus::Mfs) == married;
    let state = match current {
        Some(fs) if fits(fs) => ImplState::Ok,
        _ => ImplState::Open,
    };
    let (allowed, tail) = if married {
        (
            "mfj or mfs",
            " — compare the two with `tax estimate --split`, and record the choice with \
             `tax note decide --topic \"filing status\"`",
        )
    } else {
        ("single or hoh", "")
    };
    let mut message = format!(
        "{} on December 31, {y} (per {}): file {allowed}",
        if married { "married" } else { "unmarried" },
        last.id
    );
    match current {
        Some(fs) => message.push_str(&format!("; the scenario says {}", fs.as_str())),
        None => message.push_str(&format!("; there is no {y} scenario to compare")),
    }
    if state != ImplState::Ok {
        message.push_str(tail);
    }
    let mut imp = Implication::new(&last.id, "filing-status", ImplKind::Review, state, message)
        .cite("IRC § 7703(a)(1)");
    imp.path = Some("filing_status".into());
    imp.implied = Some(allowed.into());
    imp.current = current.map(|fs| fs.as_str().to_string());
    out.push(imp);
    if married && last.body.year() == y {
        out.push(
            Implication::new(
                &last.id,
                "w4-two-earners",
                ImplKind::Info,
                ImplState::Info,
                "married this year: each spouse's W-4 should account for the other's job \
                 (Step 2), or the joint return comes up short — `tax withholding` checks it"
                    .into(),
            )
            .cite("IRS Form W-4 (2026), Step 2"),
        );
    }
}

fn moved(fact: &Fact, ctx: &Context, out: &mut Vec<Implication>) {
    let y = ctx.year;
    let (Some(from), Some(to)) = (fact.body.from.as_deref(), fact.body.to.as_deref()) else {
        return;
    };
    let start = days_from_civil(i64::from(y), 1, 1);
    let Some(moved_on) = iso_days(&fact.body.date) else {
        return;
    };
    // Days in the old state: January 1 up to the day before the move; the
    // new state has the rest.
    let before = u16::try_from(moved_on - start).unwrap_or(0);
    let after = days_in_year(y) - before;
    let due = return_due(y);
    let last_day_before = iso_from_days(moved_on - 1).unwrap_or_default();
    for (state, days, span) in [
        (from, before, format!("through {last_day_before}")),
        (to, after, format!("from {}", fact.body.date)),
    ] {
        if NO_WAGE_TAX_STATES.contains(&state) || days == 0 {
            continue;
        }
        out.push(
            Implication::new(
                &fact.id,
                "part-year-return",
                ImplKind::Info,
                ImplState::Info,
                format!(
                    "{state} part-year resident return for {y}: resident {span} ({}); \
                     income received while resident is taxed there — check {state}'s own \
                     due date",
                    plural(usize::from(days), "day", "days")
                ),
            )
            .due(Some(due.clone()), ctx.as_of),
        );
    }
    if NO_WAGE_TAX_STATES.contains(&from) && NO_WAGE_TAX_STATES.contains(&to) {
        out.push(Implication::new(
            &fact.id,
            "no-state-return",
            ImplKind::Info,
            ImplState::Info,
            format!("neither {from} nor {to} taxes wages: no part-year wage return"),
        ));
    }
    out.push(Implication::new(
        &fact.id,
        "state-wage-split",
        ImplKind::Info,
        ImplState::Info,
        format!(
            "the {y} W-2s should split state wages between {from} and {to} (boxes 15–17, \
             one row each); a payroll left on the old state over-withholds there"
        ),
    ));
    // The MA layer is the one state the engine models: its residency days
    // are a scenario figure.
    let ma_days = match (from, to) {
        ("MA", _) => Some(before),
        (_, "MA") => Some(after),
        _ => None,
    };
    if let Some(days) = ma_days.filter(|d| *d > 0) {
        let current = ctx
            .scenario
            .and_then(|s| s.ma.as_ref())
            .map(|ma| ma.resident_days);
        let ok = current == Some(days);
        let why = format!(
            "{} MA resident days in {y}: moved {from} → {to} on {}",
            days, fact.body.date
        );
        let mut message = format!("{why} (Form 1-NR/PY)");
        match (current, ctx.scenario) {
            (Some(c), _) if !ok => message.push_str(&format!("; the scenario says {c}")),
            (None, Some(_)) => message.push_str("; the scenario has no `ma` block"),
            (None, None) => message.push_str(&format!("; there is no {y} scenario to compare")),
            _ => {}
        }
        let mut imp = Implication::new(
            &fact.id,
            "ma-resident-days",
            ImplKind::Figure,
            if ok { ImplState::Ok } else { ImplState::Open },
            message,
        )
        .cite("830 CMR 62.5A.1");
        imp.path = Some("ma.resident_days".into());
        imp.implied = Some(days.to_string());
        imp.current = current.map(|c| c.to_string());
        if !ok {
            imp = imp.command(figure_command(
                y,
                "ma.resident_days",
                &days.to_string(),
                &fact.id,
                &why,
            ));
        }
        out.push(imp);
    }
}

/// The registry entity a label names: its id, the slug of its name, its
/// name or an alias (normalized).
fn entity_for<'a>(entities: &'a [Entity], label: &str) -> Option<&'a Entity> {
    let n = norm(label);
    let s = slug(label);
    entities.iter().find(|e| {
        e.id == label || e.id == s || norm(&e.name) == n || e.aliases.iter().any(|a| norm(a) == n)
    })
}

fn job_change(fact: &Fact, ctx: &Context, out: &mut Vec<Implication>) {
    let y = ctx.year;
    let due = ctx.table.rule_for("W-2", "employer").map(|r| r.due(y));
    // The W-2 rows judge against the registry; without one they are left out.
    let labels = [fact.body.from.as_deref(), fact.body.to.as_deref()]
        .into_iter()
        .flatten()
        .filter_map(|label| ctx.entities.map(|entities| (label, entities)));
    for (label, entities) in labels {
        let entity = entity_for(entities, label);
        let expects_w2 =
            entity.is_some_and(|e| e.expected_forms.iter().any(|f| norm(f) == norm("W-2")));
        let mut imp = match (entity, expects_w2) {
            (Some(e), true) => Implication::new(
                &fact.id,
                "w2-each-employer",
                ImplKind::Task,
                ImplState::Ok,
                format!(
                    "W-2 from {label}: tracked by the checklist row for `{}`",
                    e.id
                ),
            ),
            (Some(e), false) => Implication::new(
                &fact.id,
                "w2-each-employer",
                ImplKind::Task,
                ImplState::Open,
                format!("W-2 from {label}: entity `{}` does not expect a W-2", e.id),
            )
            .command(format!("tax entities update {} --add-form W-2", e.id)),
            (None, _) => Implication::new(
                &fact.id,
                "w2-each-employer",
                ImplKind::Task,
                ImplState::Open,
                format!(
                    "W-2 from {label}: no registry entity, so the checklist will not expect it"
                ),
            )
            .command(format!(
                "tax entities add --name {} --kind employer --form W-2",
                q(label)
            )),
        };
        imp = imp.due(due.clone(), ctx.as_of);
        out.push(imp);
    }
    if fact.body.from.is_some() && fact.body.to.is_some() {
        out.push(
            Implication::new(
                &fact.id,
                "excess-social-security",
                ImplKind::Info,
                ImplState::Info,
                format!(
                    "two employers in {y}: each withholds Social Security up to the wage base \
                     on its own wages; anything over the year's maximum comes back as a \
                     credit (Schedule 3, line 11)"
                ),
            )
            .cite("IRC § 31(b)"),
        );
        out.push(
            Implication::new(
                &fact.id,
                "deferral-limit-per-person",
                ImplKind::Info,
                ImplState::Info,
                "the 401(k) elective-deferral limit is per person across both employers: \
                 add the old plan's year-to-date deferrals when setting the new one"
                    .into(),
            )
            .cite("IRC § 402(g)"),
        );
    }
}

fn subject_property<'a>(
    scenario: &'a Scenario,
    subject: Option<&str>,
) -> Vec<&'a crate::estimate::scenario::ScheduleEProperty> {
    let named: Vec<_> = scenario
        .figures
        .schedule_e
        .iter()
        .filter(|p| subject.is_some_and(|s| norm(&p.property) == norm(s)))
        .collect();
    if named.is_empty() {
        scenario.figures.schedule_e.iter().collect()
    } else {
        named
    }
}

/// A tenancy that ends with no tenant to follow: the estimate's rental
/// projection takes no rent after the date (`commands::rental_projection`).
fn lease_end(fact: &Fact, out: &mut Vec<Implication>) {
    let subject = fact.body.subject.as_deref().unwrap_or("the property");
    out.push(Implication::new(
        &fact.id,
        "rent-projection-stops",
        ImplKind::Info,
        ImplState::Info,
        format!(
            "{subject}: no rent after {} — `tax estimate` projects the rental's rent no \
             further (its rental_projection block)",
            fact.body.date
        ),
    ));
}

fn in_service(fact: &Fact, ctx: &Context, out: &mut Vec<Implication>) {
    let y = ctx.year;
    let month = &fact.body.date[..7];
    let subject = fact.body.subject.as_deref().unwrap_or("the property");
    let found = ctx.scenario.map(|s| {
        subject_property(s, fact.body.subject.as_deref())
            .iter()
            .flat_map(|p| p.assets.iter())
            .any(|a| a.placed_in_service.starts_with(month))
    });
    let (state, message) = match found {
        Some(true) => (
            ImplState::Ok,
            format!("{subject}: an asset placed in service {month} is on the rental worksheet"),
        ),
        Some(false) => (
            ImplState::Open,
            format!(
                "{subject}: no depreciable asset placed in service {month} on the scenario's \
                 schedule_e — record the building (basis, land, placed_in_service \"{month}\") \
                 so depreciation starts under the mid-month convention"
            ),
        ),
        None => (
            ImplState::Open,
            format!("{subject} placed in service {month}; there is no {y} scenario to compare"),
        ),
    };
    let mut imp = Implication::new(
        &fact.id,
        "placed-in-service-asset",
        ImplKind::Review,
        state,
        message,
    )
    .cite("IRS Pub 946, Table A-6");
    imp.path = Some("schedule_e".into());
    imp.implied = Some(month.to_string());
    out.push(imp);
    out.push(
        Implication::new(
            &fact.id,
            "form-4562",
            ImplKind::Info,
            ImplState::Info,
            format!("first-year depreciation: Form 4562 goes with the {y} return"),
        )
        .due(Some(return_due(y)), ctx.as_of)
        .cite("Form 4562 instructions"),
    );
}

fn sold(fact: &Fact, ctx: &Context, out: &mut Vec<Implication>) {
    let y = ctx.year;
    let subject = fact.body.subject.as_deref().unwrap_or("the property");
    let due = ctx.table.rule_for("1099-S", "").map(|r| r.due(y));
    out.push(
        Implication::new(
            &fact.id,
            "form-1099-s",
            ImplKind::Info,
            ImplState::Info,
            format!("{subject}: the closing agent furnishes Form 1099-S for the {y} sale"),
        )
        .due(due, ctx.as_of)
        .cite("IRC § 6045(e)"),
    );
    let Some(s) = ctx.scenario else {
        return;
    };
    let is_rental = s
        .figures
        .schedule_e
        .iter()
        .any(|p| norm(&p.property) == norm(subject));
    let mut imp = match &s.figures.rental_sale {
        Some(sale) => {
            let close = sale.close_date.as_deref();
            let ok = close == Some(fact.body.date.as_str());
            let mut imp = Implication::new(
                &fact.id,
                "rental-sale-close-date",
                ImplKind::Review,
                if ok { ImplState::Ok } else { ImplState::Open },
                match close {
                    Some(c) if ok => format!("rental_sale closes {c}, as the fact says"),
                    Some(c) => format!(
                        "rental_sale.close_date is {c}; the fact says {}",
                        fact.body.date
                    ),
                    None => format!(
                        "rental_sale has no close_date; the fact says {}",
                        fact.body.date
                    ),
                },
            );
            imp.current = close.map(str::to_string);
            imp
        }
        None if is_rental => Implication::new(
            &fact.id,
            "rental-sale-close-date",
            ImplKind::Review,
            ImplState::Open,
            format!(
                "{subject} is a rental worksheet property but the scenario has no rental_sale: \
                 record the sale (with rental_disposed: true) so the gain, the recapture and \
                 the § 469(g) release are computed"
            ),
        ),
        None => Implication::new(
            &fact.id,
            "home-sale",
            ImplKind::Info,
            ImplState::Info,
            format!(
                "{subject} is not a rental worksheet property: a main home's gain may be \
                 excluded under § 121 (reported on Form 8949 when a 1099-S was issued or the \
                 gain exceeds the exclusion)"
            ),
        )
        .cite("IRC § 121"),
    };
    if imp.code == "rental-sale-close-date" {
        imp.path = Some("rental_sale.close_date".into());
        imp.implied = Some(fact.body.date.clone());
        imp = imp.cite("IRC § 469(g)");
    }
    out.push(imp);
}

fn opened(fact: &Fact, ctx: &Context, out: &mut Vec<Implication>) {
    let y = ctx.year;
    let subject = fact.body.subject.as_deref().unwrap_or_default();
    let Some(entities) = ctx.entities else {
        return;
    };
    let imp = match entity_for(entities, subject) {
        Some(e) => Implication::new(
            &fact.id,
            "register-account",
            ImplKind::Task,
            ImplState::Ok,
            format!(
                "{subject}: registered as `{}`; its {y} forms are on the checklist",
                e.id
            ),
        ),
        None => Implication::new(
            &fact.id,
            "register-account",
            ImplKind::Task,
            ImplState::Open,
            format!(
                "{subject} opened in {y} and is not in the registry: the checklist will not \
                 expect its forms"
            ),
        )
        .command(format!(
            "tax entities add --name {} --kind <kind> --form <form>",
            q(subject)
        )),
    };
    out.push(imp);
}

fn closed(fact: &Fact, ctx: &Context, out: &mut Vec<Implication>) {
    let y = ctx.year;
    let closed_in = fact.body.year();
    if y != closed_in && y != closed_in + 1 {
        return;
    }
    let subject = fact.body.subject.as_deref().unwrap_or_default();
    let Some(entities) = ctx.entities else {
        return;
    };
    let Some(e) = entity_for(entities, subject) else {
        if y == closed_in {
            out.push(Implication::new(
                &fact.id,
                "account-status",
                ImplKind::Info,
                ImplState::Info,
                format!(
                    "{subject} closed {}: no registry entity matches it",
                    fact.body.date
                ),
            ));
        }
        return;
    };
    let status = e.lifecycle();
    let imp = if y == closed_in {
        // Its final-year forms still come for the closing year.
        if status == EntityStatus::Active {
            Implication::new(
                &fact.id,
                "account-status",
                ImplKind::Task,
                ImplState::Open,
                format!(
                    "`{}` closed {}: its {y} forms still come; mark it winding-down so later \
                     years stop expecting it",
                    e.id, fact.body.date
                ),
            )
            .command(format!("tax entities set-status {} winding-down", e.id))
        } else {
            Implication::new(
                &fact.id,
                "account-status",
                ImplKind::Task,
                ImplState::Ok,
                format!(
                    "`{}` closed {} and is {}",
                    e.id,
                    fact.body.date,
                    status.as_str()
                ),
            )
        }
    } else if status != EntityStatus::Closed {
        Implication::new(
            &fact.id,
            "account-status",
            ImplKind::Task,
            ImplState::Open,
            format!(
                "`{}` closed in {closed_in}: nothing comes for {y} — close it once its \
                 {closed_in} forms are in",
                e.id
            ),
        )
        .command(format!("tax entities set-status {} closed", e.id))
    } else {
        return;
    };
    out.push(imp);
}

/// Counts by state, for the summaries.
pub fn tally(items: &[Implication]) -> BTreeMap<&'static str, usize> {
    let mut t = BTreeMap::new();
    for i in items {
        let key = match i.state {
            ImplState::Ok => "ok",
            ImplState::Open => "open",
            ImplState::Overdue => "overdue",
            ImplState::Closed => "closed",
            ImplState::Info => "info",
        };
        *t.entry(key).or_insert(0) += 1;
    }
    t
}

/// The text line of one implication (the tables are the commands' job).
pub fn render(i: &Implication, indent: &str) -> String {
    let state = serde_json::to_value(i.state)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    let mut line = format!("{indent}[{state}] {}", i.message);
    if let Some(due) = &i.due {
        line.push_str(&format!(" (by {due})"));
    }
    if let Some(cite) = i.cite {
        line.push_str(&format!(" — {cite}"));
    }
    line.push('\n');
    if let Some(cmd) = &i.command {
        line.push_str(&format!("{indent}    → {cmd}\n"));
    }
    line
}

/// The implications of the stored facts for one year, as another command
/// embeds them (`tax estimate`, `tax checklist`, `tax next`) — the one
/// place their inputs are loaded and their read failures decided. Nothing
/// here fails the host command: an unreadable facts store yields no
/// implications, an unreadable registry leaves out the implications judged
/// against it, and each failure is reported in `errors`.
pub struct YearView {
    pub implications: Vec<Implication>,
    pub errors: Vec<ReadError>,
}

/// One input that did not read, typed so a consumer can tell an empty view
/// (`facts`, `due_dates`: no implications at all) from a partial one
/// (`registry`: only the registry-dependent implications are missing)
/// without matching message text.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReadError {
    pub part: ReadPart,
    pub message: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReadPart {
    /// The facts store: the view is empty.
    Facts,
    /// The due-date table: the view is empty.
    DueDates,
    /// The entity registry: `w2-each-employer`, `register-account` and
    /// `account-status` are left out; the rest is present.
    Registry,
    /// The year's scenario (present but not loadable): the figure and
    /// review implications are judged as if there were no scenario; the
    /// rest is present.
    Scenario,
}

impl ReadPart {
    /// What the view lost — the one statement of each part's consequence.
    pub fn consequence(self) -> &'static str {
        match self {
            ReadPart::Facts => "the facts store does not read; no implications are shown",
            ReadPart::DueDates => "the due-date table does not read; no implications are shown",
            ReadPart::Registry => {
                "the registry does not read; the implications that check it are left out"
            }
            ReadPart::Scenario => {
                "the scenario does not load; implied figures and reviews are judged without it"
            }
        }
    }
}

impl ReadError {
    pub fn new(part: ReadPart, message: String) -> Self {
        ReadError { part, message }
    }

    pub fn warning(&self) -> String {
        format!(
            "warning: facts: {} ({})",
            self.part.consequence(),
            self.message
        )
    }
}

fn read_error(part: ReadPart, e: CliError) -> ReadError {
    ReadError {
        part,
        message: e.to_string(),
    }
}

/// [`for_facts`] over the store's facts; an unreadable store is an empty
/// view with a `facts` error.
pub fn for_year(store: &Store, year: u16, as_of: &str, scenario: Option<&Scenario>) -> YearView {
    match load(store) {
        Ok(facts) => for_facts(store, &facts, year, as_of, scenario),
        Err(e) => YearView {
            implications: Vec::new(),
            errors: vec![read_error(ReadPart::Facts, e)],
        },
    }
}

/// The implications of `facts` (already loaded) for one year: loads the
/// due table and the registry and decides their read failures — the one
/// assembly of a [`Context`] outside the tests.
pub fn for_facts(
    store: &Store,
    facts: &[Fact],
    year: u16,
    as_of: &str,
    scenario: Option<&Scenario>,
) -> YearView {
    if facts.is_empty() {
        return YearView {
            implications: Vec::new(),
            errors: Vec::new(),
        };
    }
    let table = match due_dates::load() {
        Ok(t) => t,
        Err(e) => {
            return YearView {
                implications: Vec::new(),
                errors: vec![read_error(ReadPart::DueDates, e)],
            }
        }
    };
    let mut errors = Vec::new();
    let entities = match store.load_entities() {
        Ok(entities) => Some(entities),
        Err(e) => {
            errors.push(read_error(ReadPart::Registry, e));
            None
        }
    };
    let implications = implications(
        facts,
        &Context {
            year,
            as_of,
            scenario,
            entities: entities.as_deref(),
            table: &table,
        },
    );
    YearView {
        implications,
        errors,
    }
}

impl YearView {
    /// The one block shape every host command embeds: `{ open,
    /// implications[], errors[] { part, message } }`, keeping the
    /// implications `keep` selects (in this view's order).
    pub fn block(&self, keep: impl Fn(&Implication) -> bool) -> serde_json::Value {
        let items: Vec<&Implication> = self.implications.iter().filter(|i| keep(i)).collect();
        serde_json::json!({
            "open": items.iter().filter(|i| i.needs_action()).count(),
            "implications": items,
            "errors": self.errors,
        })
    }

    /// The stderr lines for the read failures, shared by the text views.
    pub fn warnings(errors: &serde_json::Value) -> Vec<String> {
        serde_json::from_value::<Vec<ReadError>>(errors.clone())
            .unwrap_or_default()
            .iter()
            .map(ReadError::warning)
            .collect()
    }
}

/// Every `(figure path, fact id)` whose live ledger entry is sourced
/// `fact:<id>`, in path order — read through the typed ledger entry, so an
/// entry that does not parse is skipped (the scenario's own load names it).
pub fn cited(scenario: &serde_json::Value) -> Vec<(String, String)> {
    let Some(sources) = scenario
        .get("sources")
        .and_then(serde_json::Value::as_object)
    else {
        return Vec::new();
    };
    sources
        .iter()
        .filter_map(|(path, entry)| {
            let entry: SourceEntry = serde_json::from_value(entry.clone()).ok()?;
            (entry.source.kind == SourceKind::Fact).then(|| (path.clone(), entry.source.reference))
        })
        .collect()
}

/// One figure sourced `fact:<id>`, in one year's scenario.
#[derive(Debug, Clone, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct Citation {
    pub year: u16,
    pub figure: String,
    pub fact: String,
}

/// A scenario (or the scenario listing, `year: None`) that could not be
/// read, so its citations are unknown — never reported as "none".
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct UnreadScenario {
    pub year: Option<u16>,
    pub message: String,
}

/// Every figure, in every year's scenario, sourced `fact:<id>` — the one
/// walk of the fact ↔ figure relation, shared by `tax facts remove` and the
/// doctor's `fact-links` check. Facts span years, so every scenario is
/// read; one that does not read is in `unreadable`.
#[derive(Debug, Clone, Default)]
pub struct Citations {
    pub figures: Vec<Citation>,
    pub unreadable: Vec<UnreadScenario>,
}

pub fn citations(store: &Store) -> Citations {
    let mut out = Citations::default();
    let names = match store
        .backend()
        .list_files_recursive(crate::estimate::scenario::ESTIMATES_DIR)
    {
        Ok(names) => names,
        Err(e) => {
            out.unreadable.push(UnreadScenario {
                year: None,
                message: e.to_string(),
            });
            return out;
        }
    };
    for name in names {
        let Some(year) = crate::estimate::scenario::scenario_year_of(&name) else {
            continue;
        };
        match Scenario::load_value(store, year) {
            Ok((raw, _)) => {
                out.figures
                    .extend(cited(&raw).into_iter().map(|(figure, fact)| Citation {
                        year,
                        figure,
                        fact,
                    }))
            }
            Err(e) => out.unreadable.push(UnreadScenario {
                year: Some(year),
                message: e.to_string(),
            }),
        }
    }
    out.figures.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drive::Backend;

    fn body(kind: FactKind, date: &str) -> FactBody {
        FactBody {
            kind,
            date: date.into(),
            subject: None,
            from: None,
            to: None,
            ssn: None,
            trump_pilot: None,
            note: None,
            source: SourceRef {
                kind: SourceKind::Owner,
                reference: "stated".into(),
            },
            recorded_on: "2026-10-01".into(),
            session: None,
        }
    }

    fn fact(id: &str, mut b: FactBody) -> Fact {
        b.normalize().unwrap();
        Fact {
            id: id.into(),
            body: b,
            history: vec![],
        }
    }

    fn birth(id: &str, date: &str, ssn: SsnStatus) -> Fact {
        let mut b = body(FactKind::Birth, date);
        b.subject = Some("child-a".into());
        b.ssn = Some(ssn);
        fact(id, b)
    }

    fn scenario(json: &str) -> Scenario {
        Scenario::from_value(&serde_json::from_str(json).unwrap(), 2026, "test").unwrap()
    }

    fn entity(id: &str, forms: &[&str], status: &str) -> Entity {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": id, "kind": "employer",
            "expected_forms": forms, "status": status,
        }))
        .unwrap()
    }

    fn run(
        facts: &[Fact],
        s: Option<&Scenario>,
        entities: &[Entity],
        as_of: &str,
    ) -> Vec<Implication> {
        let table = due_dates::load().unwrap();
        implications(
            facts,
            &Context {
                year: 2026,
                as_of,
                scenario: s,
                entities: Some(entities),
                table: &table,
            },
        )
    }

    fn by_code<'a>(v: &'a [Implication], code: &str) -> Vec<&'a Implication> {
        v.iter().filter(|i| i.code == code).collect()
    }

    /// A 529 beneficiary: `--to` is required, `--from` optional and never
    /// the same person. A change to the household's child is a gift with the
    /// year's Form 709 date; to the spouse, none; to someone tax-cli cannot
    /// place, a decision. The designation an account opened with implies
    /// nothing.
    #[test]
    fn a_change_of_beneficiary_implies_a_gift_by_generation() {
        let mut b = body(FactKind::Beneficiary, "2026-06-15");
        b.subject = Some("sample-529".into());
        assert!(b.clone().normalize().unwrap_err().contains("needs --to"));
        b.from = Some("taxpayer".into());
        b.to = Some("taxpayer".into());
        assert!(b
            .clone()
            .normalize()
            .unwrap_err()
            .contains("two different people"));
        let change = |id: &str, from: Option<&str>, to: &str| {
            let mut b = body(FactKind::Beneficiary, "2026-06-15");
            b.subject = Some("sample-529".into());
            b.from = from.map(Into::into);
            b.to = Some(to.into());
            fact(id, b)
        };
        let child = birth("birth-a", "2026-05-01", SsnStatus::Pending);
        let facts = [
            child,
            change("opened", None, "taxpayer"),
            change("to-child", Some("taxpayer"), "child-a"),
            change("to-spouse", Some("taxpayer"), "spouse"),
            change("to-friend", Some("taxpayer"), "friend"),
        ];
        let v = run(&facts, None, &[], "2026-11-23");
        let gift = by_code(&v, "gift-beneficiary-change");
        assert_eq!(gift.len(), 1);
        assert_eq!(gift[0].fact, "to-child");
        assert_eq!(gift[0].due.as_deref(), Some("2027-04-15"));
        assert_eq!(gift[0].command.as_deref(), Some("tax gifts --year 2026"));
        assert!(gift[0].message.contains("tax gifts add --fact to-child"));
        assert_eq!(
            gift[0].cite,
            Some("§ 529(c)(5)(B); Prop. Treas. Reg. § 1.529-5(b)(3)(ii)")
        );
        let none = by_code(&v, "beneficiary-change-no-gift");
        assert_eq!((none.len(), none[0].due.as_deref()), (1, None));
        assert_eq!(
            by_code(&v, "beneficiary-change-generation")[0].fact,
            "to-friend"
        );
        assert!(v.iter().all(|i| i.fact != "opened"));
        // Each message reads as one sentence: no indentation leaks into it.
        for i in v.iter().filter(|i| i.fact.starts_with("to-")) {
            assert!(!i.message.contains("  "), "{}: {:?}", i.code, i.message);
        }
        assert_eq!(v.iter().filter(|i| i.fact.starts_with("to-")).count(), 3);
        assert_eq!(
            generation("spouse", "child-a", &["child-a"]),
            Generation::Lower
        );
        assert_eq!(
            generation("child-a", "child-b", &["child-a", "child-b"]),
            Generation::Same
        );
        assert_eq!(
            generation("child-a", "taxpayer", &["child-a"]),
            Generation::Unplaced
        );
    }

    #[test]
    fn normalize_checks_each_kind() {
        let mut b = body(FactKind::Move, "2026-3-1");
        b.from = Some("ma".into());
        b.to = Some("fl".into());
        b.normalize().unwrap();
        assert_eq!(
            (b.date.as_str(), b.from.as_deref(), b.to.as_deref()),
            ("2026-03-01", Some("MA"), Some("FL"))
        );

        let mut b = body(FactKind::Move, "2026-03-01");
        b.from = Some("MA".into());
        b.to = Some("XX".into());
        assert!(b.normalize().unwrap_err().contains("not a US state code"));
        b.to = Some("MA".into());
        assert!(b.normalize().unwrap_err().contains("two different states"));

        let mut b = body(FactKind::Birth, "2026-11-15");
        assert!(b.normalize().unwrap_err().contains("needs a subject"));
        b.subject = Some("child-a".into());
        b.normalize().unwrap();
        assert_eq!(
            b.ssn,
            Some(SsnStatus::Pending),
            "a birth's SSN defaults to pending"
        );

        let mut b = body(FactKind::Marriage, "2026-02-30");
        assert!(b.normalize().unwrap_err().contains("not an ISO date"));
        let mut b = body(FactKind::Marriage, "2026-06-01");
        b.ssn = Some(SsnStatus::Pending);
        assert!(b
            .normalize()
            .unwrap_err()
            .contains("--ssn belongs to a birth"));
        let mut b = body(FactKind::Marriage, "2026-06-01");
        b.trump_pilot = Some(PilotElection::Elected);
        assert!(b
            .normalize()
            .unwrap_err()
            .contains("--trump-pilot belongs to a birth"));
        let mut b = body(FactKind::Marriage, "2026-06-01");
        b.from = Some("x".into());
        assert!(b.normalize().unwrap_err().contains("--from/--to"));
        let mut b = body(FactKind::JobChange, "2026-06-01");
        assert!(b.normalize().unwrap_err().contains("--from and/or --to"));
        let mut b = body(FactKind::Marriage, "2026-06-01");
        b.source.kind = SourceKind::Fact;
        assert!(b.normalize().unwrap_err().contains("outside evidence"));

        assert_eq!(
            derive_id(FactKind::Birth, Some("Child A"), "2026-11-15"),
            "birth-child-a-2026-11-15"
        );
        assert_eq!(
            derive_id(FactKind::Move, None, "2026-03-01"),
            "move-2026-03-01"
        );
    }

    #[test]
    fn a_birth_implies_the_ctc_count_the_ssn_and_the_windows() {
        let facts = [birth("birth-a", "2026-11-15", SsnStatus::Pending)];
        let s = scenario(
            r#"{"schema":"estimate-scenario/v1","filing_status":"mfj","wages":"1000","hsa_coverage":"self_only"}"#,
        );
        let v = run(&facts, Some(&s), &[], "2026-11-20");
        let ctc = by_code(&v, "dependents-ctc")[0];
        assert_eq!((ctc.kind, ctc.state), (ImplKind::Figure, ImplState::Open));
        assert_eq!(
            (ctc.implied.as_deref(), ctc.current.as_deref()),
            (Some("1"), Some("0"))
        );
        let cmd = ctc.command.as_deref().unwrap();
        assert!(cmd.starts_with("tax note figure dependents_ctc --year 2026 --value 1 --source fact:birth-a --why '"), "{cmd}");

        let ssn = by_code(&v, "ssn-before-filing")[0];
        assert_eq!(
            (ssn.state, ssn.due.as_deref()),
            (ImplState::Open, Some("2027-04-15"))
        );
        assert!(ssn
            .command
            .as_deref()
            .unwrap()
            .contains("tax facts update birth-a --ssn received"));

        for code in [
            "health-plan-special-enrollment",
            "dependent-care-fsa-window",
        ] {
            let w = by_code(&v, code)[0];
            assert_eq!(
                (w.kind, w.state, w.due.as_deref(), w.days_left),
                (
                    ImplKind::Window,
                    ImplState::Open,
                    Some("2026-12-15"),
                    Some(25)
                )
            );
        }
        assert_eq!(by_code(&v, "hsa-coverage-tier").len(), 1);

        // The window closes; the count is satisfied once the scenario says so.
        let s = scenario(
            r#"{"schema":"estimate-scenario/v1","filing_status":"mfj","dependents_ctc":1}"#,
        );
        let v = run(&facts, Some(&s), &[], "2026-12-16");
        assert_eq!(
            by_code(&v, "dependent-care-fsa-window")[0].state,
            ImplState::Closed
        );
        let ctc = by_code(&v, "dependents-ctc")[0];
        assert_eq!((ctc.state, ctc.command.as_ref()), (ImplState::Ok, None));
        assert!(by_code(&v, "hsa-coverage-tier").is_empty());

        // SSN received: done; a later year still counts the child but asks nothing.
        let facts = [birth("birth-a", "2026-11-15", SsnStatus::Received)];
        let v = run(&facts, None, &[], "2027-05-01");
        assert_eq!(by_code(&v, "ssn-before-filing")[0].state, ImplState::Ok);
        let ctc = by_code(&v, "dependents-ctc")[0];
        assert_eq!((ctc.state, ctc.current.as_ref()), (ImplState::Open, None));
    }

    fn run_in(year: u16, facts: &[Fact], as_of: &str) -> Vec<Implication> {
        let table = due_dates::load().unwrap();
        implications(
            facts,
            &Context {
                year,
                as_of,
                scenario: None,
                entities: Some(&[]),
                table: &table,
            },
        )
    }

    fn with_pilot(mut f: Fact, election: PilotElection) -> Fact {
        f.body.trump_pilot = Some(election);
        f
    }

    #[test]
    fn a_birth_in_the_pilot_years_asks_for_the_trump_account_election() {
        let facts = [birth("birth-a", "2026-11-15", SsnStatus::Pending)];
        let v = run(&facts, None, &[], "2026-11-20");
        let pilot = by_code(&v, "trump-account-pilot")[0];
        assert_eq!(
            (pilot.kind, pilot.state, pilot.due.as_ref(), pilot.days_left),
            (ImplKind::Task, ImplState::Open, None, None)
        );
        assert_eq!(
            pilot.cite,
            Some("IRC §§ 530A, 6434; https://www.irs.gov/instructions/i4547")
        );
        for part in [
            "child-a can get the $1,000 Trump account pilot contribution from the U.S. Treasury",
            "Form 4547",
            "at any time",
            "with the e-filed return (the IRS calls that fastest)",
            "by mail",
            "online if trumpaccounts.gov offers it",
            "an SSN issued before the election",
            "a U.S. citizen child",
            "qualifying child",
            "pilot box (line 7)",
            "opening the account alone does not bring the deposit",
            "no parent income limit",
            "The SSN is still pending",
        ] {
            assert!(pilot.message.contains(part), "{part}: {}", pilot.message);
        }
        assert_eq!(
            pilot.command.as_deref(),
            Some("tax facts update birth-a --trump-pilot elected --source <kind>:<ref>")
        );
        assert!(!pilot.is_dated(), "no date, so not on the checklist");

        // SSN in hand: nothing left to wait for.
        let facts = [birth("birth-a", "2026-11-15", SsnStatus::Received)];
        let v = run(&facts, None, &[], "2026-11-20");
        assert!(!by_code(&v, "trump-account-pilot")[0]
            .message
            .contains("still pending"));

        // The form has no deadline: open past the return's date, with no
        // date in the rendered line.
        let v = run(&facts, None, &[], "2027-06-01");
        let pilot = by_code(&v, "trump-account-pilot")[0];
        assert_eq!(
            (pilot.state, pilot.due.as_ref(), pilot.days_left),
            (ImplState::Open, None, None)
        );
        let line = render(pilot, "");
        assert!(!line.contains("(by "), "{line}");
    }

    #[test]
    fn the_pilot_covers_births_from_2025_through_2028() {
        for (date, covered) in [
            ("2024-12-31", false),
            ("2025-01-01", true),
            ("2028-12-31", true),
            ("2029-01-01", false),
        ] {
            let year: u16 = date[..4].parse().unwrap();
            let facts = [birth("birth-a", date, SsnStatus::Received)];
            let v = run_in(year, &facts, date);
            assert_eq!(
                by_code(&v, "trump-account-pilot").len(),
                usize::from(covered),
                "{date}"
            );
        }
    }

    #[test]
    fn an_unmade_pilot_election_stays_open_until_the_fact_records_one() {
        // Born 2025, nothing recorded: still asked in 2026, since Form 4547
        // has no deadline.
        let facts = [birth("birth-a", "2025-06-01", SsnStatus::Received)];
        let v = run_in(2026, &facts, "2026-11-02");
        let pilot = by_code(&v, "trump-account-pilot")[0];
        assert_eq!(
            (pilot.state, pilot.due.as_ref(), pilot.fact.as_str()),
            (ImplState::Open, None, "birth-a")
        );

        // Recorded in the birth year: done, with what happens next.
        let elected = with_pilot(
            birth("birth-a", "2026-11-15", SsnStatus::Received),
            PilotElection::Elected,
        );
        let v = run(std::slice::from_ref(&elected), None, &[], "2026-12-01");
        let pilot = by_code(&v, "trump-account-pilot")[0];
        assert_eq!((pilot.state, pilot.command.as_ref()), (ImplState::Ok, None));
        assert!(
            pilot.message.contains("activate the account"),
            "{}",
            pilot.message
        );
        // A later year asks nothing.
        let v = run_in(2027, std::slice::from_ref(&elected), "2027-02-01");
        assert!(by_code(&v, "trump-account-pilot").is_empty());

        let declined = with_pilot(
            birth("birth-a", "2026-11-15", SsnStatus::Received),
            PilotElection::Declined,
        );
        let v = run(std::slice::from_ref(&declined), None, &[], "2026-12-01");
        assert_eq!(by_code(&v, "trump-account-pilot")[0].state, ImplState::Ok);
        let v = run_in(2027, &[declined], "2027-02-01");
        assert!(by_code(&v, "trump-account-pilot").is_empty());
    }

    #[test]
    fn the_dependent_care_fsa_window_names_the_earned_income_cap() {
        let facts = [birth("birth-a", "2026-11-15", SsnStatus::Pending)];
        let v = run(&facts, None, &[], "2026-11-20");
        let window = by_code(&v, "dependent-care-fsa-window")[0];
        for part in [
            "mid-year election change",
            "lesser spouse's earned income",
            "non-working spouse",
            "usually worth nothing",
            "full-time student",
            "unable to care for themselves",
            "$250 a month",
            "$500",
        ] {
            assert!(window.message.contains(part), "{part}: {}", window.message);
        }
        assert_eq!(
            window.cite,
            Some("Treas. Reg. § 1.125-4(c); IRC §§ 129(b), 21(d)(2)")
        );
    }

    #[test]
    fn recorded_care_asks_for_the_children_under_13_as_qualifying_persons() {
        // Born 2013 turns 13 in 2026 (under 13 for part of it); born 2012
        // was 13 all year; born 2026 qualifies from the birth.
        let facts = [
            birth("thirteen-all-year", "2012-06-01", SsnStatus::Received),
            birth("turns-13", "2013-12-31", SsnStatus::Received),
            birth("newborn", "2026-11-15", SsnStatus::Pending),
        ];
        // No care recorded: nothing asked.
        let s = scenario(r#"{"schema":"estimate-scenario/v1","filing_status":"mfj"}"#);
        let v = run(&facts, Some(&s), &[], "2026-11-20");
        assert!(by_code(&v, "dependent-care-qualifying-persons").is_empty());

        let s = scenario(
            r#"{"schema":"estimate-scenario/v1","filing_status":"mfj",
                "credits":{"dependent_care_fsa":"2000"}}"#,
        );
        let v = run(&facts, Some(&s), &[], "2026-11-20");
        let care = by_code(&v, "dependent-care-qualifying-persons")[0];
        assert_eq!(
            (
                care.state,
                care.implied.as_deref(),
                care.current.as_deref(),
                care.fact.as_str()
            ),
            (ImplState::Open, Some("2"), Some("0"), "newborn")
        );
        assert!(care.command.as_deref().unwrap().starts_with(
            "tax note figure credits.dependent_care_qualifying_persons --year 2026 --value 2 \
             --source fact:newborn"
        ));

        let s = scenario(
            r#"{"schema":"estimate-scenario/v1","filing_status":"mfj",
                "credits":{"dependent_care_paid":"500","dependent_care_qualifying_persons":2}}"#,
        );
        let v = run(&facts, Some(&s), &[], "2026-11-20");
        let care = by_code(&v, "dependent-care-qualifying-persons")[0];
        assert_eq!((care.state, care.command.as_ref()), (ImplState::Ok, None));
    }

    #[test]
    fn only_children_under_17_at_year_end_count() {
        let facts = [
            birth("old", "2009-12-31", SsnStatus::Received),
            birth("young", "2010-01-01", SsnStatus::Received),
            birth("future", "2027-01-01", SsnStatus::Pending),
        ];
        let v = run(&facts, None, &[], "2026-10-01");
        let ctc = by_code(&v, "dependents-ctc")[0];
        assert_eq!(
            (ctc.implied.as_deref(), ctc.fact.as_str()),
            (Some("1"), "young")
        );
        assert!(
            by_code(&v, "ssn-before-filing").is_empty(),
            "received in an earlier year: nothing to do"
        );
        assert!(by_code(&v, "dependent-care-fsa-window").is_empty());
    }

    #[test]
    fn a_move_out_of_ma_implies_resident_days_and_a_part_year_return() {
        let mut b = body(FactKind::Move, "2026-03-24");
        b.from = Some("MA".into());
        b.to = Some("FL".into());
        let facts = [fact("move-a", b)];
        let s = scenario(
            r#"{"schema":"estimate-scenario/v1","filing_status":"mfj","ma":{"resident_days":80}}"#,
        );
        let v = run(&facts, Some(&s), &[], "2026-10-01");
        let days = by_code(&v, "ma-resident-days")[0];
        // January 1 through March 23.
        assert_eq!(
            (days.implied.as_deref(), days.current.as_deref(), days.state),
            (Some("82"), Some("80"), ImplState::Open)
        );
        assert!(days.command.as_deref().unwrap().starts_with(
            "tax note figure ma.resident_days --year 2026 --value 82 --source fact:move-a"
        ));
        let ret = by_code(&v, "part-year-return");
        assert_eq!(ret.len(), 1, "FL taxes no wages");
        assert!(ret[0].message.starts_with("MA part-year"));

        // Into MA: the rest of the year.
        let mut b = body(FactKind::Move, "2026-03-24");
        b.from = Some("FL".into());
        b.to = Some("MA".into());
        let v = run(&[fact("move-b", b)], None, &[], "2026-10-01");
        assert_eq!(
            by_code(&v, "ma-resident-days")[0].implied.as_deref(),
            Some("283")
        );

        // Two no-tax states: no return, no MA figure.
        let mut b = body(FactKind::Move, "2026-03-24");
        b.from = Some("TX".into());
        b.to = Some("FL".into());
        let v = run(&[fact("move-c", b)], None, &[], "2026-10-01");
        assert!(by_code(&v, "part-year-return").is_empty());
        assert_eq!(by_code(&v, "no-state-return").len(), 1);
        assert!(by_code(&v, "ma-resident-days").is_empty());
    }

    #[test]
    fn the_latest_marital_event_decides_the_filing_status() {
        let single = scenario(r#"{"schema":"estimate-scenario/v1","filing_status":"single"}"#);
        let mfj = scenario(r#"{"schema":"estimate-scenario/v1","filing_status":"mfj"}"#);
        let facts = [fact("marriage-a", body(FactKind::Marriage, "2026-12-31"))];
        let v = run(&facts, Some(&single), &[], "2026-10-01");
        let fs = by_code(&v, "filing-status")[0];
        assert_eq!(
            (fs.state, fs.current.as_deref()),
            (ImplState::Open, Some("single"))
        );
        assert!(fs.message.contains("tax estimate --split"));
        assert_eq!(by_code(&v, "w4-two-earners").len(), 1);
        assert_eq!(
            by_code(&run(&facts, Some(&mfj), &[], "2026-10-01"), "filing-status")[0].state,
            ImplState::Ok
        );

        let facts = [
            fact("marriage-a", body(FactKind::Marriage, "2020-06-01")),
            fact("divorce-a", body(FactKind::Divorce, "2026-06-01")),
        ];
        let v = run(&facts, Some(&mfj), &[], "2026-10-01");
        let fs = by_code(&v, "filing-status")[0];
        assert_eq!((fs.fact.as_str(), fs.state), ("divorce-a", ImplState::Open));
        // A divorce after the year does not count.
        let facts = [
            fact("marriage-a", body(FactKind::Marriage, "2020-06-01")),
            fact("divorce-a", body(FactKind::Divorce, "2027-01-01")),
        ];
        let v = run(&facts, Some(&mfj), &[], "2026-10-01");
        assert_eq!(by_code(&v, "filing-status")[0].state, ImplState::Ok);
    }

    #[test]
    fn a_job_change_expects_a_w2_from_each_employer() {
        let mut b = body(FactKind::JobChange, "2026-07-01");
        b.from = Some("Old Co".into());
        b.to = Some("new-co".into());
        let facts = [fact("job-a", b)];
        let entities = [entity("new-co", &["W-2"], "active")];
        let v = run(&facts, None, &entities, "2026-10-01");
        let w2 = by_code(&v, "w2-each-employer");
        assert_eq!(w2.len(), 2);
        assert_eq!(w2[0].state, ImplState::Open);
        assert_eq!(
            w2[0].command.as_deref(),
            Some("tax entities add --name 'Old Co' --kind employer --form W-2")
        );
        assert_eq!(
            (w2[1].state, w2[0].due.as_deref()),
            (ImplState::Ok, Some("2027-02-01"))
        );
        assert_eq!(by_code(&v, "excess-social-security").len(), 1);

        // No readable registry: the rows that judge against it are left
        // out, never reported as "no registry entity".
        let table = due_dates::load().unwrap();
        let v = implications(
            &facts,
            &Context {
                year: 2026,
                as_of: "2026-10-01",
                scenario: None,
                entities: None,
                table: &table,
            },
        );
        assert!(by_code(&v, "w2-each-employer").is_empty());
        assert_eq!(by_code(&v, "excess-social-security").len(), 1);
    }

    #[test]
    fn property_and_account_events_check_the_worksheet_and_the_registry() {
        let mut b = body(FactKind::PropertyInService, "2026-06-15");
        b.subject = Some("Unit B".into());
        let placed = fact("pis-a", b);
        let with = scenario(
            r#"{"schema":"estimate-scenario/v1","filing_status":"mfj",
            "schedule_e":[{"property":"unit b","assets":[{"basis":"100000","placed_in_service":"2026-06"}]}]}"#,
        );
        let without = scenario(r#"{"schema":"estimate-scenario/v1","filing_status":"mfj"}"#);
        assert_eq!(
            by_code(
                &run(
                    std::slice::from_ref(&placed),
                    Some(&with),
                    &[],
                    "2026-10-01"
                ),
                "placed-in-service-asset"
            )[0]
            .state,
            ImplState::Ok
        );
        assert_eq!(
            by_code(
                &run(&[placed], Some(&without), &[], "2026-10-01"),
                "placed-in-service-asset"
            )[0]
            .state,
            ImplState::Open
        );

        let mut b = body(FactKind::PropertySold, "2026-09-30");
        b.subject = Some("unit b".into());
        let v = run(&[fact("sold-a", b.clone())], Some(&with), &[], "2026-10-01");
        assert_eq!(
            by_code(&v, "rental-sale-close-date")[0].state,
            ImplState::Open
        );
        assert_eq!(
            by_code(&v, "form-1099-s")[0].due.as_deref(),
            Some("2027-02-16")
        );
        b.subject = Some("home".into());
        let v = run(&[fact("sold-b", b)], Some(&without), &[], "2026-10-01");
        assert_eq!(by_code(&v, "home-sale").len(), 1);

        let mut b = body(FactKind::AccountClosed, "2026-05-01");
        b.subject = Some("bank-a".into());
        let closed = fact("closed-a", b);
        let active = [entity("bank-a", &["1099-INT"], "active")];
        let v = run(std::slice::from_ref(&closed), None, &active, "2026-10-01");
        assert_eq!(
            by_code(&v, "account-status")[0].command.as_deref(),
            Some("tax entities set-status bank-a winding-down")
        );
        let table = due_dates::load().unwrap();
        let next = implications(
            std::slice::from_ref(&closed),
            &Context {
                year: 2027,
                as_of: "2027-03-01",
                scenario: None,
                entities: Some(&active),
                table: &table,
            },
        );
        assert_eq!(
            next[0].command.as_deref(),
            Some("tax entities set-status bank-a closed")
        );
        let shut = [entity("bank-a", &["1099-INT"], "closed")];
        assert!(implications(
            &[closed],
            &Context {
                year: 2027,
                as_of: "2027-03-01",
                scenario: None,
                entities: Some(&shut),
                table: &table
            }
        )
        .is_empty());

        let mut b = body(FactKind::AccountOpened, "2026-02-01");
        b.subject = Some("Broker B".into());
        let v = run(&[fact("open-a", b)], None, &[], "2026-10-01");
        assert_eq!(by_code(&v, "register-account")[0].state, ImplState::Open);
    }

    #[test]
    fn the_store_round_trips_sorted_and_rejects_a_bad_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(Backend::Mount(dir.path().to_path_buf()));
        assert!(load(&store).unwrap().is_empty());
        let a = birth("b-late", "2026-11-15", SsnStatus::Pending);
        let mut c = body(FactKind::Marriage, "2020-06-01");
        c.normalize().unwrap();
        let b = Fact {
            id: "m-early".into(),
            body: c,
            history: vec![],
        };
        save(&store, vec![a.clone(), b.clone()]).unwrap();
        let back = load(&store).unwrap();
        assert_eq!(
            back.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(),
            vec!["m-early", "b-late"]
        );
        assert_eq!(back[1], a);

        let path = dir.path().join(FACTS_FILE);
        std::fs::write(&path, r#"{"schema":"tax-facts/v1","facts":[{"id":"x","kind":"birth","date":"2026-01-01","source":{"kind":"owner","ref":"r"},"recorded_on":"2026-01-01"}]}"#).unwrap();
        assert!(load(&store)
            .unwrap_err()
            .to_string()
            .contains("needs a subject"));
        std::fs::write(&path, r#"{"schema":"tax-facts/v1","facts":[{"id":"x","kind":"marriage","date":"2026-01-01","typo":1,"source":{"kind":"owner","ref":"r"},"recorded_on":"2026-01-01"}]}"#).unwrap();
        assert!(load(&store).unwrap_err().to_string().contains("corrupt"));
        std::fs::write(&path, r#"{"schema":"tax-facts/v9","facts":[]}"#).unwrap();
        assert!(load(&store)
            .unwrap_err()
            .to_string()
            .contains("expected `tax-facts/v1`"));
    }

    #[test]
    fn return_due_rolls_past_a_weekend() {
        assert_eq!(return_due(2026), "2027-04-15");
        // April 15, 2028 is a Saturday, and D.C. Emancipation Day (Sunday
        // the 16th) is observed Monday the 17th: the deadline is Tuesday.
        assert_eq!(return_due(2027), "2028-04-18");
    }
}
