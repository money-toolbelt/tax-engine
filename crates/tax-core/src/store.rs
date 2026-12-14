//! The sensitive-data store, over either backend (local mount or the Drive
//! store — see drive.rs). Everything personal lives in the data root — the
//! Drive `Tax Docs` folder — never in this repo. The layout is the
//! *established human-curated* pattern, which the CLI adapts to rather than
//! replacing (docs/data-contract.md):
//!
//! ```text
//! <data_root>/               # Drive "Tax Docs"
//!   entities.json            # this registry (tax-entities/v1)
//!   inbox/                   # unsorted drops awaiting triage
//!   exports/                 # CLI-generated reports
//!   <YYYY>/                  # one folder per TAX year, at top level
//!     notes.md               # dated free-form notes
//!     <Provider or Category>/...   # free-form, human-first tree
//! ```
//!
//! Documents are matched to entities and forms by NAME, not by a rigid
//! location: the `[Year]_[DocType]_[Source]_...` filename convention plus
//! provider-named folders let the checklist work over the existing tree.

use crate::error::CliError;
use serde::{Deserialize, Serialize};

use crate::drive::{Backend, FileEntry};
use crate::estimate::amount::Rate;
use crate::estimate::schedule_e::PropertyKey;

pub const ENTITIES_SCHEMA: &str = "tax-entities/v1";
pub const ENTITIES_FILE: &str = "entities.json";
/// Unsorted drops awaiting triage, at the root of the store.
pub const INBOX_DIR: &str = "inbox";

/// A payer/provider expected to produce tax documents: an employer, a
/// brokerage, a loan servicer, a property platform. The registry is the
/// backbone of the yearly checklist and of prior-year analysis.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entity {
    /// Stable slug used for matching and cross-references.
    pub id: String,
    pub name: String,
    /// Vocabulary (soft, grows with the domain): employer | brokerage | bank |
    /// credit-card | crypto-exchange | loan-servicer | mortgage-servicer |
    /// property | platform | government | insurer | hsa-custodian |
    /// retirement | utility | pharmacy | other
    pub kind: String,
    /// Form types this entity is expected to send (e.g. "1099-B", "W-2").
    /// Use "1099" for consolidated-1099 issuers so any 1099 filename counts.
    #[serde(default)]
    pub expected_forms: Vec<String>,
    /// Other names the tree files this entity under — a nickname folder, an
    /// acronym in a filename. Matched like the id: a whole path component or
    /// whole token, same normalization, never a substring — and at any
    /// length (`M1` works; the 3-char floor is for words derived from the
    /// name, not for names the owner typed). The recall knob.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// Words of this entity's OWN name/id that must not claim a file on their
    /// own (they are pruned from the fragment rule) — for a distinctive-
    /// looking word that collides with a folder or another entity. The
    /// precision knob; the id, name and aliases always match regardless. A
    /// value that is none of the entity's own words (`derived_words`) is
    /// kept but changes nothing — the CLI says so when it is set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_tokens: Vec<String>,
    /// active | winding-down | closed. `winding-down` marks an entity whose
    /// activity trend suggests it may not recur (e.g. interest income
    /// shrinking toward zero, an emptied account) — the checklist keeps it
    /// but flags it, and `tax pull` stops spawning its provider (its stored
    /// captures still count). `closed` drops it from the checklist too.
    #[serde(default = "default_status")]
    pub status: String,
    /// Tax years this entity appeared on a return or sent documents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub years_seen: Vec<u16>,
    /// Family CLI binary that can fetch this entity's documents (e.g. "pmac").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_cli: Option<String>,
    /// The profile of [`Self::source_cli`] this entity's login is
    /// (`vgd --profile <NAME>`). A family CLI holds one sign-in per profile
    /// and picks none by itself, so the household says it here. Two
    /// entities on one CLI can name different profiles (two people with a
    /// login each); see [`source_profile`] for what a read does then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_profile: Option<String>,
    /// Names [`Self::source_profile`] had before, for the same login: a
    /// profile renamed in its CLI. Captures recorded under one still count
    /// ([`crate::capture_store`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub former_source_profiles: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// The issuer's Employer Identification Number, `NN-NNNNNNN` — the
    /// stable identity behind a name that drifts (a rebrand, a merger, a
    /// servicer renamed between years). Optional; unique across the
    /// registry when present. Detection takes an EIN printed on a document
    /// as the strongest entity evidence, and the checklist claims a path
    /// component that is the EIN, so a renamed issuer resolves to the same
    /// record. Lives only in the data root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ein: Option<String>,
    /// Whose return this entity's documents and figures belong to:
    /// `taxpayer`, `spouse`, or `joint`. Absent means unattributed. A
    /// joint entity's figures are divided by [`Self::taxpayer_share`]. It
    /// is read only for the per-spouse `filing_split` the scenario carries
    /// (the taxpayer is `spouse_a`, the spouse is `spouse_b`) and for the
    /// checklist's per-return view. A joint return computes the same
    /// with or without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<Owner>,
    /// For a `joint` entity, the taxpayer's percent of its figures (the
    /// spouse holds the rest), as a decimal string strictly between 0 and
    /// 100. Absent means an even split. Only a joint entity carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taxpayer_share: Option<String>,
    /// The rental property this entity serves — its property manager, loan
    /// servicer, association or insurer — as a property KEY: the property
    /// manager's portal id for the property, or words of its address
    /// (`oak`, `12 oak`). Entities sharing a key are one property group,
    /// and each group is one Schedule E worksheet: the rental fill routes
    /// the owner-ledger rows to the group whose key matches the row's
    /// property, a keyed loan servicer's ledger to its group, and divides
    /// each worksheet by its group's owner (`commands::schedule_e_fill`).
    /// Absent on every entity, the fill models one property, as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub property: Option<String>,
    /// The account inside its provider's login this entity is, by the tag
    /// the provider's rows carry ([`crate::stamps::AccountTag::number`]; fpp:
    /// the plan number's last four, its `account_id`). For a login that
    /// serves several accounts that are each their own entity: a 529 plan
    /// per beneficiary under one fpp sign-in. Read by the 529 readers (the
    /// gift ledger, the checklist's Form 1099-Q) through
    /// the predecessor's `education::claims`. Absent, the entity claims its
    /// provider's only account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

/// An account tag as typed or as a row carries it, for comparison: trimmed,
/// without a leading ellipsis or mask (`…0000`, `***0000`, `x0000`), and
/// lowercased.
pub fn account_key(raw: &str) -> String {
    raw.trim()
        .trim_start_matches(['…', '.', '*', 'x', 'X', '#'])
        .trim()
        .to_ascii_lowercase()
}

/// Whose return an entity belongs to ([`Entity::owner`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Owner {
    Taxpayer,
    Spouse,
    Joint,
}

impl Owner {
    pub const ALL: [&'static str; 3] = ["taxpayer", "spouse", "joint"];

    pub fn parse(raw: &str) -> Option<Owner> {
        match raw.trim() {
            "taxpayer" => Some(Owner::Taxpayer),
            "spouse" => Some(Owner::Spouse),
            "joint" => Some(Owner::Joint),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Owner::Taxpayer => "taxpayer",
            Owner::Spouse => "spouse",
            Owner::Joint => "joint",
        }
    }
}

/// A joint entity's taxpayer share as the registry stores it: a percent
/// strictly between 0 and 100 with at most four decimals, `%` optional
/// (`60`, `62.5%`). Returned canonical (`62.5`). A share of 0 or 100 is
/// refused: that entity belongs to one person, so it is `--owner spouse`
/// or `--owner taxpayer`.
pub fn parse_share(raw: &str) -> Result<String, String> {
    let t = raw.trim().trim_end_matches('%').trim();
    let bad = || {
        format!(
            "`{}` is not a share — expected a percent between 0 and 100, e.g. 60",
            raw.trim()
        )
    };
    let pct = Rate::parse(t).map_err(|_| bad())?;
    let frac = t.split_once('.').map_or(0, |(_, f)| f.len());
    if frac > 4 {
        return Err(bad());
    }
    let millionths = pct.millionths();
    if millionths <= 0 || millionths >= 100_000_000 {
        return Err(format!(
            "share `{}` must be strictly between 0 and 100 — an entity wholly one person's \
             is `--owner taxpayer` or `--owner spouse`",
            raw.trim()
        ));
    }
    Ok(pct.to_string())
}

/// The fraction of an entity's figures that is the taxpayer's — what the
/// `filing_split` routing multiplies by: 1 for `taxpayer`, 0 for `spouse`,
/// the share (default one half) for `joint`. `Ok(None)` when unattributed;
/// `Err` names a stored share that does not parse (a hand edit).
pub fn taxpayer_fraction(entity: &Entity) -> Result<Option<Rate>, String> {
    match entity.owner {
        None => Ok(None),
        Some(Owner::Taxpayer) => Ok(Some(Rate::from_millionths(1_000_000))),
        Some(Owner::Spouse) => Ok(Some(Rate::from_millionths(0))),
        Some(Owner::Joint) => match entity.taxpayer_share.as_deref() {
            None => Ok(Some(Rate::from_millionths(500_000))),
            Some(raw) => {
                let pct = parse_share(raw)
                    .and_then(|c| Rate::parse(&c))
                    .map_err(|e| format!("entity `{}`: taxpayer_share {e}", entity.id))?;
                Ok(Some(Rate::from_millionths(pct.millionths() / 100)))
            }
        },
    }
}

/// How the entities linking one provider CLI attribute it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliOwner {
    /// No entity attributes it: its figures route nowhere.
    Unattributed,
    /// Every linking entity that is attributed agrees on this taxpayer
    /// fraction (an unattributed sibling follows them).
    Fraction(Rate),
    /// The linking entities disagree, or a stored share does not parse;
    /// the reason names them.
    Conflict(String),
}

/// The attribution of a provider CLI across every entity linking it (any
/// status). One CLI serves one account set, so its entities must agree.
pub fn cli_owner(entities: &[Entity], cli: &str) -> CliOwner {
    group_owner(
        entities.iter().filter(|e| e.linked_cli() == Some(cli)),
        &format!("linking `{cli}`"),
    )
}

/// The profile a provider CLI is read with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceProfile {
    /// No linking entity names one: the CLI is called without `--profile`,
    /// and the output says so.
    Unnamed,
    /// Every linking entity names this one.
    Named(String),
    /// They name different ones, or one of them names none: the CLI is not
    /// called. The reason names the entities. A profile is never picked.
    Refused(String),
}

impl SourceProfile {
    pub fn name(&self) -> Option<&str> {
        match self {
            SourceProfile::Named(name) => Some(name),
            SourceProfile::Unnamed | SourceProfile::Refused(_) => None,
        }
    }
}

/// The profile to read `cli` with, across the entities linking it. The one
/// place that decides it. A closed entity has no say while another is open:
/// its login is not read any more. One pull reads a CLI once, so two logins
/// are refused here rather than one of them being picked.
pub fn source_profile(entities: &[Entity], cli: &str) -> SourceProfile {
    let linked: Vec<&Entity> = entities
        .iter()
        .filter(|e| e.linked_cli() == Some(cli))
        .collect();
    let open: Vec<&Entity> = linked
        .iter()
        .copied()
        .filter(|e| e.lifecycle() != EntityStatus::Closed)
        .collect();
    let members = if open.is_empty() { linked } else { open };
    let mut named: Vec<(&str, &str)> = Vec::new();
    let mut unnamed: Vec<&str> = Vec::new();
    for e in members {
        match e.linked_profile() {
            Some(p) => named.push((e.id.as_str(), p)),
            None => unnamed.push(e.id.as_str()),
        }
    }
    let Some(((_, first), rest)) = named.split_first() else {
        return SourceProfile::Unnamed;
    };
    if rest.iter().any(|(_, p)| p != first) {
        let each: Vec<String> = named.iter().map(|(id, p)| format!("{id}: `{p}`")).collect();
        return SourceProfile::Refused(format!(
            "the entities linking `{cli}` name different profiles ({}) — two logins at one \
             provider in one pull are not supported yet, and none is picked; nothing was read",
            each.join(", ")
        ));
    }
    if let Some(id) = unnamed.first() {
        return SourceProfile::Refused(format!(
            "`{}` names no profile for `{cli}` while its siblings name `{first}` — nothing was \
             read; name it with `tax entities update {id} --source-profile <NAME>`",
            unnamed.join("`, `")
        ));
    }
    SourceProfile::Named((*first).to_string())
}

/// The profile a login has now, for `recorded`: itself when an entity linking
/// `cli` names it, the present name when it is one that entity had before
/// ([`Entity::former_source_profiles`]), and `None` when it is no linked login.
pub fn current_profile<'a>(entities: &'a [Entity], cli: &str, recorded: &str) -> Option<&'a str> {
    let linked = || entities.iter().filter(|e| e.linked_cli() == Some(cli));
    linked()
        .filter_map(Entity::linked_profile)
        .find(|p| *p == recorded)
        .or_else(|| {
            linked()
                .find(|e| e.former_source_profiles.iter().any(|f| f == recorded))
                .and_then(Entity::linked_profile)
        })
}

/// Every name the login read as `profile` at `cli` has had: that one first, then
/// the former names the entities naming it record. What is recorded under any of
/// them is this login's; nothing else is.
pub fn login_names(entities: &[Entity], cli: &str, profile: &str) -> Vec<String> {
    let mut names = vec![profile.to_string()];
    for e in entities
        .iter()
        .filter(|e| e.linked_cli() == Some(cli) && e.linked_profile() == Some(profile))
    {
        for former in &e.former_source_profiles {
            if !names.contains(former) {
                names.push(former.clone());
            }
        }
    }
    names
}

/// The entity a message about the login `profile` at `cli` names: one whose
/// profile it is now, an open one first. Never another login's, which a command
/// printed with its id would rename.
pub fn login_entity<'a>(entities: &'a [Entity], cli: &str, profile: &str) -> Option<&'a Entity> {
    let mut named: Vec<&Entity> = entities
        .iter()
        .filter(|e| e.linked_cli() == Some(cli) && e.linked_profile() == Some(profile))
        .collect();
    named.sort_by_key(|e| e.lifecycle() == EntityStatus::Closed);
    named.first().copied()
}

/// The profiles the entities linking `cli` name, each once.
pub fn named_profiles<'a>(entities: &'a [Entity], cli: &str) -> Vec<&'a str> {
    let mut out: Vec<&str> = Vec::new();
    for p in entities
        .iter()
        .filter(|e| e.linked_cli() == Some(cli))
        .filter_map(Entity::linked_profile)
    {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// The owner a set of entities agrees on. `what` names the set in the
/// conflict message ("linking `pmac`", "feeding property `oak`").
pub fn group_owner<'a>(members: impl Iterator<Item = &'a Entity>, what: &str) -> CliOwner {
    let mut seen: Vec<(&str, Rate)> = Vec::new();
    for e in members {
        match taxpayer_fraction(e) {
            Ok(Some(f)) => seen.push((e.id.as_str(), f)),
            Ok(None) => {}
            Err(why) => return CliOwner::Conflict(why),
        }
    }
    match seen.split_first() {
        None => CliOwner::Unattributed,
        Some(((_, f), rest)) if rest.iter().all(|(_, g)| g == f) => CliOwner::Fraction(*f),
        Some(_) => CliOwner::Conflict(format!(
            "the entities {what} ({}) are attributed differently — set one owner on \
             each with `tax entities update <id> --owner …`",
            seen.iter()
                .map(|(id, _)| *id)
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// The distinct property keys the registry names ([`Entity::property`]),
/// in registry order, each as first spelled. Empty when no entity carries
/// one — the single-property household.
pub fn property_keys(entities: &[Entity]) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for key in entities.iter().filter_map(Entity::property_key) {
        if !keys.iter().any(|k| PropertyKey::same(k, key)) {
            keys.push(key.to_string());
        }
    }
    keys
}

fn default_status() -> String {
    "active".into()
}

/// An entity's lifecycle status, typed. `winding-down` and `closed` are
/// **inactive**: `tax pull` does not spawn their providers by default (their
/// stored captures still feed the fills) — see docs/estimation.md.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EntityStatus {
    Active,
    WindingDown,
    Closed,
}

impl EntityStatus {
    /// The registry string. An unrecognized value (a hand edit — the CLI
    /// only ever writes the three) reads as active, the status the pull
    /// treated every non-`closed` entity as before statuses gated it.
    pub fn parse(s: &str) -> EntityStatus {
        match s.trim() {
            "winding-down" => EntityStatus::WindingDown,
            "closed" => EntityStatus::Closed,
            _ => EntityStatus::Active,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            EntityStatus::Active => "active",
            EntityStatus::WindingDown => "winding-down",
            EntityStatus::Closed => "closed",
        }
    }

    pub fn is_active(self) -> bool {
        self == EntityStatus::Active
    }
}

impl Entity {
    pub fn lifecycle(&self) -> EntityStatus {
        EntityStatus::parse(&self.status)
    }

    /// The EIN's nine digits (no hyphen), when one is registered and well
    /// formed — the key every EIN comparison uses.
    pub fn ein_digits(&self) -> Option<String> {
        self.ein
            .as_deref()
            .and_then(|e| parse_ein(e).ok())
            .map(|e| norm(&e))
    }

    /// The trimmed, non-empty `source_cli`, if any.
    pub fn linked_cli(&self) -> Option<&str> {
        self.source_cli
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// The trimmed, non-empty `source_profile`, if any.
    pub fn linked_profile(&self) -> Option<&str> {
        self.source_profile
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// The trimmed property key ([`Self::property`]), if it has a letter or
    /// digit to compare by ([`PropertyKey`]) — "has a key" and "which key"
    /// follow one rule, so a hand-edited `--` keys nothing.
    pub fn property_key(&self) -> Option<&str> {
        self.property
            .as_deref()
            .map(str::trim)
            .filter(|s| !PropertyKey::new(s).is_empty())
    }

    /// Whether this entity belongs to the property group `key`.
    pub fn has_property(&self, key: &str) -> bool {
        self.property_key()
            .is_some_and(|k| PropertyKey::same(k, key))
    }
}

/// The status of a provider CLI as the pull sees it: the MOST active status
/// among the entities linking it (a CLI shared by an active and a closed
/// entity still has live business), or `None` when no entity links it.
pub fn cli_status(entities: &[Entity], cli: &str) -> Option<EntityStatus> {
    entities
        .iter()
        .filter(|e| e.linked_cli() == Some(cli))
        .map(Entity::lifecycle)
        .min()
}

/// An EIN as the registry stores it: `NN-NNNNNNN`. Accepts the hyphenated
/// form or nine bare digits (surrounding whitespace ignored); anything else
/// is an error naming the expected shape.
pub fn parse_ein(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    let nine: String = t.chars().filter(|c| *c != '-').collect();
    let hyphen_ok = !t.contains('-') || (t.len() == 10 && t.as_bytes()[2] == b'-');
    if hyphen_ok && nine.len() == 9 && nine.chars().all(|c| c.is_ascii_digit()) {
        Ok(format!("{}-{}", &nine[..2], &nine[2..]))
    } else {
        Err(format!(
            "`{t}` is not an EIN — expected nine digits, `NN-NNNNNNN`"
        ))
    }
}

/// The entity a command names: by id first, else — when `key` is an EIN —
/// the entity registering that EIN, so a script holding only the number
/// printed on a form reaches the same record whatever it is called now.
pub fn find_entity<'a>(entities: &'a [Entity], key: &str) -> Option<&'a Entity> {
    let key = key.trim();
    entities.iter().find(|e| e.id == key).or_else(|| {
        let ein = parse_ein(key).ok()?;
        ein_holder(entities, &ein, "")
    })
}

/// An entity other than `except_id` that registers this EIN (any spelling
/// [`parse_ein`] accepts).
pub fn ein_holder<'a>(entities: &'a [Entity], ein: &str, except_id: &str) -> Option<&'a Entity> {
    let key = norm(ein);
    entities
        .iter()
        .filter(|e| e.id != except_id)
        .find(|e| e.ein_digits().as_deref() == Some(key.as_str()))
}

#[derive(Debug, Serialize, Deserialize)]
struct EntityFile {
    schema: String,
    entities: Vec<Entity>,
}

pub const CHECKLIST_SCHEMA: &str = "tax-checklist-records/v1";
/// The checklist's own records, at the root beside the registry: the forms
/// the owner marked as not coming, and why. Kept out of the year folders so
/// it is never counted as a document.
pub const CHECKLIST_FILE: &str = "checklist.json";

/// An expected form that will not arrive for a tax year, and why ("account
/// closed before any 2026 activity") — recorded once so no later session has
/// to re-derive it. Keyed by year, entity id and form (form compared
/// normalized, as the checklist matches forms).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FormSkip {
    pub year: u16,
    pub entity: String,
    pub form: String,
    pub reason: String,
    /// ISO date the skip was recorded.
    pub recorded: String,
}

impl FormSkip {
    pub fn is_for(&self, year: u16, entity: &str, form: &str) -> bool {
        self.year == year && self.entity == entity && norm(&self.form) == norm(form)
    }
}

/// The recorded skip for this year, entity and form, if any.
pub fn skip_for<'a>(
    skips: &'a [FormSkip],
    year: u16,
    entity: &str,
    form: &str,
) -> Option<&'a FormSkip> {
    skips.iter().find(|s| s.is_for(year, entity, form))
}

#[derive(Debug, Serialize, Deserialize)]
struct ChecklistFile {
    schema: String,
    #[serde(default)]
    skips: Vec<FormSkip>,
}

pub struct Store {
    backend: Backend,
    /// What the readers left out and why, each sentence once
    /// ([`Store::take_notes`]).
    notes: std::sync::Mutex<std::collections::BTreeSet<String>>,
}

impl Store {
    pub fn new(backend: Backend) -> Self {
        Self {
            backend,
            notes: std::sync::Mutex::default(),
        }
    }

    /// Record that a reader left something out, and why. Where the
    /// predecessor printed such a note to stderr once per run, tax-core
    /// keeps it here for the caller to show.
    pub(crate) fn note(&self, why: String) {
        self.notes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(why);
    }

    /// Every note recorded by the reads through this store since the last
    /// take, sorted and each once, and empty the record. A computation
    /// takes them once before its reads (dropping notes of earlier reads,
    /// which may be stale) and once after, so its notes are its own. The
    /// record is the store's, so a `Store` serves one computation at a time:
    /// two run at once over one store would take each other's notes.
    pub fn take_notes(&self) -> Vec<String> {
        std::mem::take(
            &mut *self
                .notes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
        .into_iter()
        .collect()
    }

    pub fn backend(&self) -> &Backend {
        &self.backend
    }

    /// Missing registry reads as empty — a fresh data root has no entities
    /// yet. A *corrupt* registry is an error, never silently discarded.
    pub fn load_entities(&self) -> Result<Vec<Entity>, CliError> {
        let Some(raw) = self.backend.read_file(ENTITIES_FILE)? else {
            return Ok(Vec::new());
        };
        let file: EntityFile = serde_json::from_str(&raw).map_err(|e| {
            CliError::Other(format!(
                "{} is corrupt: {e}",
                self.backend.display_path(ENTITIES_FILE)
            ))
        })?;
        self.check_schema(ENTITIES_FILE, &file.schema, ENTITIES_SCHEMA)?;
        Ok(file.entities)
    }

    /// Tests only: write the registry, as the predecessor's tests did.
    #[cfg(test)]
    pub fn save_entities(&self, entities: Vec<Entity>) -> Result<(), CliError> {
        let file = EntityFile {
            schema: ENTITIES_SCHEMA.into(),
            entities,
        };
        let body = serde_json::to_string_pretty(&file)
            .map_err(|e| CliError::Other(format!("serializing entities: {e}")))?;
        self.backend.write_file(ENTITIES_FILE, &(body + "\n"))
    }

    /// Every recorded skip. A missing file reads as none; a corrupt one is
    /// an error, never silently discarded (it holds the owner's reasons).
    pub fn load_skips(&self) -> Result<Vec<FormSkip>, CliError> {
        let Some(raw) = self.backend.read_file(CHECKLIST_FILE)? else {
            return Ok(Vec::new());
        };
        let file: ChecklistFile = serde_json::from_str(&raw).map_err(|e| {
            CliError::Other(format!(
                "{} is corrupt: {e}",
                self.backend.display_path(CHECKLIST_FILE)
            ))
        })?;
        self.check_schema(CHECKLIST_FILE, &file.schema, CHECKLIST_SCHEMA)?;
        Ok(file.skips)
    }

    /// A registry file written under another schema version is refused, as
    /// `facts::load` and the scenario reader refuse theirs: a newer writer's
    /// renamed fields would otherwise read back as their defaults.
    fn check_schema(&self, rel: &str, found: &str, expected: &str) -> Result<(), CliError> {
        if found == expected {
            return Ok(());
        }
        Err(CliError::Other(format!(
            "{} declares schema `{found}`, expected `{expected}`",
            self.backend.display_path(rel)
        )))
    }

    pub fn notes_rel(year: u16) -> String {
        format!("{year}/notes.md")
    }

    pub fn read_notes(&self, year: u16) -> Result<Option<String>, CliError> {
        self.backend.read_file(&Self::notes_rel(year))
    }

    /// Every document file in the year's tree (year-relative paths).
    /// Hidden files/dirs and notes.md are excluded.
    pub fn year_files(&self, year: u16) -> Result<Vec<String>, CliError> {
        Ok(self
            .year_entries(year)?
            .into_iter()
            .map(|e| e.rel)
            .collect())
    }

    /// [`Store::year_files`] with each file's size, time and content hash,
    /// from the same listing. For browsing: a part of the year's tree on a
    /// mount that will not open is left out with a warning ([`Store::browse`]).
    pub fn year_entries(&self, year: u16) -> Result<Vec<FileEntry>, CliError> {
        Ok(year_documents(self.browse(&year.to_string())?))
    }

    /// [`Store::year_entries`] for a reader that must not go on with part of
    /// the year: a listing that cannot read all of it fails whole. The rental
    /// projection reads the prior year's Form 1098 here, since the estimate
    /// it feeds is recorded.
    pub fn year_entries_whole(&self, year: u16) -> Result<Vec<FileEntry>, CliError> {
        Ok(year_documents(
            self.backend.list_entries(&year.to_string())?,
        ))
    }

    /// Untriaged drops in `inbox/` (inbox-relative paths, with sizes). For
    /// browsing, like [`Store::year_entries`].
    pub fn inbox_files(&self) -> Result<Vec<FileEntry>, CliError> {
        let files = self.browse(INBOX_DIR)?;
        Ok(files.into_iter().filter(|e| visible(&e.rel)).collect())
    }

    /// A listing of `rel` for browsing. The predecessor kept a mount's
    /// partial listing here; a data root handed over whole lists whole.
    fn browse(&self, rel: &str) -> Result<Vec<FileEntry>, CliError> {
        self.backend.list_entries(rel)
    }

    /// Where a document filed for `year` into `folder` lands.
    pub fn filed_rel(year: u16, folder: &str, filename: &str) -> String {
        format!("{year}/{}/{filename}", folder.trim_matches('/'))
    }
}

/// The documents among a year folder's files: no `notes.md`, nothing hidden.
fn year_documents(files: Vec<FileEntry>) -> Vec<FileEntry> {
    files
        .into_iter()
        .filter(|e| e.rel != "notes.md")
        .filter(|e| visible(&e.rel))
        .collect()
}

/// Whether a store-relative path is a document in some year's tree
/// (`<YYYY>/…`): what [`Store::year_entries`] lists for that year, seen from
/// the data root.
pub fn is_year_document(rel: &str) -> bool {
    let Some((_, in_year)) = rel.split_once('/') else {
        return false;
    };
    in_year_folder(rel) && in_year != "notes.md" && visible(in_year)
}

/// Whether a store-relative path is a year's folder or lies inside one.
pub fn in_year_folder(rel: &str) -> bool {
    let year = rel.split('/').next().unwrap_or(rel);
    year.len() == 4 && year.bytes().all(|b| b.is_ascii_digit())
}

/// Skip dotfiles and anything inside a dot-directory — Drive and macOS both
/// scatter these (`.DS_Store`, sync sentinels) and they are never documents.
fn visible(rel: &str) -> bool {
    !rel.split('/').any(|c| c.starts_with('.'))
}

/// Build the canonical filename from the naming convention (see
/// docs/data-contract.md):
///
/// ```text
/// [TaxYear]_[DocType]_[Source]_[Details]_[original_filename].ext
/// ```
///
/// Rename-with-*prefix*: the original filename survives as the suffix, so
/// provenance is never lost. A document that already carries this year's
/// prefix for this form and entity — by id, display name or alias, exactly
/// the names the checklist claims by — is returned unchanged rather than
/// gaining a second prefix (re-filing something previously filed) — UNLESS an
/// explicit `details` is given, which the caller uses to *distinguish* a
/// second document from an already-filed one (so it must always take effect,
/// otherwise the no-overwrite path's "use --details" advice would be a dead
/// end for an already-canonical name).
pub fn canonical_filename(
    year: u16,
    form: &str,
    entity: &Entity,
    details: Option<&str>,
    original: &str,
) -> String {
    let original = original.rsplit('/').next().unwrap_or(original).trim();
    let has_details = details.map(segment).is_some_and(|d| !d.is_empty());
    if !has_details && already_canonical(original, year, form, entity) {
        return original.to_string();
    }
    let mut parts = vec![year.to_string(), segment(form), segment(&entity.id)];
    if let Some(d) = details.map(segment).filter(|d| !d.is_empty()) {
        parts.push(d);
    }
    parts.push(original.to_string());
    parts.join("_")
}

/// Is this name already `[year]_..._[form]_..._[source]...`? Matching reuses
/// the checklist's own rules (`file_matches_form`, and `has_component` over
/// the same `names` — id, display name, aliases — that `entity_matches`
/// accepts), so "already canonical" means exactly "already counts for this
/// entity+form".
fn already_canonical(original: &str, year: u16, form: &str, entity: &Entity) -> bool {
    original.starts_with(&format!("{year}_"))
        && file_matches_form(original, form)
        && names(entity).any(|n| has_component(original, n))
}

/// One `_`-delimited filename segment. `_` is the field separator and spaces
/// make paths awkward to type, so both collapse to `-`; runs collapse to one.
fn segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut dash = false;
    for c in raw.trim().chars() {
        if c.is_ascii_alphanumeric() || c == '.' || c == '-' && !dash {
            out.push(c);
            dash = c == '-';
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

/// Does a file (year-relative path) belong to this entity? Two rules, both
/// on WHOLE tokens, never substrings:
///
/// 1. **Exact** — a path component (a folder, or a `_`-delimited filename
///    field; the canonical name carries the entity id as one) IS the id, the
///    display name, one of the entity's `aliases`, or its registered `ein`
///    (compared as nine digits, so `NN-NNNNNNN` and the bare run both count).
/// 2. **Fragment** — a distinctive whole word of the id or name appears as a
///    whole token (a component split further on `-`, space and `.`): a
///    `Schwab/` folder claims `charles-schwab`; `IRS Correspondence/` and
///    `Utilities/TPL-2026-bill.pdf` claim `irs` and `tpl`. Words that name a
///    KIND of business (`GENERIC_WORDS`) never count, nor do the entity's
///    own `exclude_tokens`. Name words must be ≥ 4 chars; the id's own
///    tokens (and the whole id/name) ≥ 3 — an acronym id is MORE distinctive
///    than a long word, and holding it to the name threshold would leave
///    such entities matchable only by exact component. An alias is
///    owner-explicit and claims as a whole token at any length.
///
/// The mechanism stops there; per-entity policy lives on the registry
/// record (`aliases` for recall, `exclude_tokens` for precision) so a
/// collision in the owner's tree is a `tax entities update`, not a release.
///
/// A substring rule let the `irs` entity claim everything under `Repairs/`,
/// and a vendor with "Property" in its name claim every file under a
/// `Rental Property/` folder. Two failure directions remain, deliberately
/// unequal in cost. OVER-claim: a distinctive-looking folder word shared with
/// an entity's name still claims through the fragment rule — that surfaces
/// as `review` in the checklist, never as `received` for a form the filename
/// doesn't carry. UNDER-claim: an entity whose every word is generic or
/// under 3 chars matches only exactly, and a document the owner already has
/// shows as `pending` — the costlier direction, which is why the fragment
/// rule admits short id tokens at all (and why `aliases` exist).
pub fn entity_matches(entity: &Entity, rel_path: &str) -> bool {
    if names(entity).any(|n| has_component(rel_path, n)) {
        return true;
    }
    if entity
        .ein_digits()
        .is_some_and(|ein| has_component(rel_path, &ein))
    {
        return true;
    }
    fragment_token(entity, rel_path).is_some()
}

/// The fragment rule's word set: [`derived_words`] minus kind words
/// (`GENERIC_WORDS`) and the owner's `exclude_tokens`. One definition for
/// the checklist and for document detection (docs_detect.rs).
pub(crate) fn distinctive_words(entity: &Entity) -> Vec<String> {
    let excluded: Vec<String> = entity.exclude_tokens.iter().map(|t| norm(t)).collect();
    derived_words(entity)
        .into_iter()
        .filter(|w| !GENERIC_WORDS.contains(&w.as_str()) && !excluded.contains(w))
        .collect()
}

/// The token of `rel_path`, as the path spells it, that claims it for
/// `entity` by the fragment rule: a [`distinctive_words`] word, or an alias
/// (owner-explicit, so unpruned and at any length — the floors are for
/// derived words). Split by [`raw_tokens`].
pub(crate) fn fragment_token<'a>(entity: &Entity, rel_path: &'a str) -> Option<&'a str> {
    let words = distinctive_words(entity);
    let aliases: Vec<String> = entity
        .aliases
        .iter()
        .map(|a| norm(a))
        .filter(|a| !a.is_empty())
        .collect();
    raw_tokens(rel_path).find(|raw| {
        let t = norm(raw);
        words.contains(&t) || aliases.contains(&t)
    })
}

/// The words the fragment rule derives from an entity's own id and name —
/// the id's tokens and the whole id/name at ≥ 3 chars, the name's words at
/// ≥ 4 — BEFORE kind words and `exclude_tokens` are pruned. Public so the
/// CLI can tell the owner when an `--exclude-token` names none of them.
pub fn derived_words(entity: &Entity) -> Vec<String> {
    entity
        .id
        .split(['-', '_'])
        .chain([entity.id.as_str(), entity.name.as_str()])
        .map(norm)
        .filter(|w| w.len() >= 3)
        .chain(
            entity
                .name
                .split([' ', '-', '_', '.', '/'])
                .map(norm)
                .filter(|w| w.len() >= 4),
        )
        .collect()
}

/// Every name the tree may use for this entity — id, display name, aliases
/// — the set both the checklist and the renamer recognize.
pub(crate) fn names(entity: &Entity) -> impl Iterator<Item = &str> {
    [entity.id.as_str(), entity.name.as_str()]
        .into_iter()
        .chain(entity.aliases.iter().map(String::as_str))
}

/// Whole tokens of a path, as the path spells them: components split further
/// on `-`, space and `.`, compared after [`norm`]. Short tokens ("fl", "v1",
/// "co") are noise for derived words, whose ≥ 3 / ≥ 4 floors already exclude
/// them by equality; only an alias can be short.
fn raw_tokens(rel_path: &str) -> impl Iterator<Item = &str> + '_ {
    rel_path
        .split(['/', '_', '-', ' ', '.'])
        .filter(|t| !norm(t).is_empty())
}

/// Words that name a KIND of business rather than a business — never
/// distinctive enough to claim a file on their own ("Property" is in both a
/// property manager's and a landscaper's name, and in the rental's folder).
/// Kind words only: per-entity disambiguation is the registry's job, not
/// this list's.
const GENERIC_WORDS: &[&str] = &[
    "property",
    "management",
    "maintenance",
    "financial",
    "services",
    "service",
    "group",
    "company",
    "holdings",
    "insurance",
    "savings",
    "finance",
    "bank",
    "capital",
    "trust",
    "plan",
    "technologies",
    // legal-form suffixes — kind words the 3-char id-token rule would
    // otherwise admit ("...-services-llc" must not claim `Other LLC/`)
    "llc",
    "inc",
    "corp",
];

/// Does a whole path component — a folder, or a `_`-delimited filename
/// field, extension stripped — EQUAL `needle` after normalization ("Charles
/// Schwab" → "charlesschwab", the canonical `charles-schwab` field → same)?
/// The one exact-match rule shared by the checklist (`entity_matches`) and
/// the renamer (`already_canonical`), so a file the renamer leaves alone is
/// a file the checklist claims. Never a substring test: "irs" is not a
/// component of `2026_receipt_repairs.pdf`.
pub(crate) fn has_component(rel_path: &str, needle: &str) -> bool {
    let needle = norm(needle);
    !needle.is_empty()
        && rel_path
            .split(['/', '_'])
            .map(|c| norm(strip_extension(c)))
            .any(|c| c == needle)
}

/// "stmt.pdf" → "stmt"; a dotted field that is not a document extension
/// ("v1.2") stays whole.
fn strip_extension(field: &str) -> &str {
    field.rsplit_once('.').map_or(
        field,
        |(stem, ext)| if is_extension(ext) { stem } else { field },
    )
}

fn is_extension(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "pdf"
            | "png"
            | "jpg"
            | "jpeg"
            | "csv"
            | "txt"
            | "json"
            | "xlsx"
            | "xls"
            | "docx"
            | "heic"
            | "md"
            // the financial exports .gitignore names
            | "ofx"
            | "qfx"
            | "txf"
    )
}

/// Does the FILENAME (not the folders) carry this form id? "1099-B" matches
/// `2026_1099B_consolidated.pdf`; a consolidated issuer registered with form
/// "1099" matches any 1099-flavored filename.
pub fn file_matches_form(rel_path: &str, form: &str) -> bool {
    let file = rel_path.rsplit('/').next().unwrap_or(rel_path);
    norm(file).contains(&norm(form))
}

/// Is `form` received for `entity` among the year's files — a file the
/// entity claims whose FILENAME carries the form (the checklist's
/// `received` rule, shared with the doctor's close-out hint)?
pub fn form_received(entity: &Entity, files: &[String], form: &str) -> bool {
    files
        .iter()
        .any(|f| entity_matches(entity, f) && file_matches_form(f, form))
}

/// What filing or renaming a batch of documents does to the checklist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChecklistEffect {
    /// Does the target entity claim any document of the batch?
    pub claimed: bool,
    /// Do the batch's names confirm at least one of its expected forms?
    pub received: bool,
    /// The target entity's expected forms the batch's names confirm.
    pub confirms: Vec<String>,
    /// Its forms received after the change that were not before.
    pub newly: Vec<String>,
    /// Its forms still not received after the change.
    pub pending: Vec<String>,
    /// `(entity id, form)` pairs, for ANY entity, received before the change
    /// and not after — a rename can take away a form the old name confirmed.
    pub lost: Vec<(String, String)>,
}

/// The checklist effect of a change to the year's tree: `before` and
/// `after` are the year's files (year-relative) on either side of it,
/// `batch` the documents the change filed or renamed (their new names). One
/// rule for `docs file` and `docs rename`, built on [`form_received`].
pub fn checklist_effect(
    entities: &[Entity],
    entity: &Entity,
    before: &[String],
    after: &[String],
    batch: &[String],
) -> ChecklistEffect {
    let forms = |keep: &dyn Fn(&str) -> bool| -> Vec<String> {
        entity
            .expected_forms
            .iter()
            .filter(|f| keep(f))
            .cloned()
            .collect()
    };
    let confirms = forms(&|f| form_received(entity, batch, f));
    let lost = entities
        .iter()
        .flat_map(|e| {
            e.expected_forms
                .iter()
                .filter(|f| form_received(e, before, f) && !form_received(e, after, f))
                .map(|f| (e.id.clone(), f.clone()))
                .collect::<Vec<_>>()
        })
        .collect();
    ChecklistEffect {
        claimed: batch.iter().any(|f| entity_matches(entity, f)),
        received: !confirms.is_empty(),
        newly: forms(&|f| form_received(entity, after, f) && !form_received(entity, before, f)),
        pending: forms(&|f| !form_received(entity, after, f)),
        confirms,
        lost,
    }
}

/// Could the year's files show `entity` ready to close? Only a winding-down
/// entity that registers expected forms — one expecting nothing has nothing
/// to prove. Callers list the year's files only when some entity answers
/// yes (the doctor's close-out hint, the fetch's form-season gate).
pub fn close_out_candidate(entity: &Entity) -> bool {
    entity.lifecycle() == EntityStatus::WindingDown && !entity.expected_forms.is_empty()
}

/// Is a winding-down entity ready to close — every form it expects received
/// among the year's files? The one rule `tax doctor` hints on and `tax fetch`
/// stops probing on.
pub fn ready_to_close(entity: &Entity, files: &[String]) -> bool {
    close_out_candidate(entity)
        && entity
            .expected_forms
            .iter()
            .all(|form| form_received(entity, files, form))
}

/// Stable id from a display name: "Charles Schwab" → "charles-schwab".
pub fn slug(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut dash = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    out.trim_end_matches('-').to_string()
}

/// Normalize for name↔path matching: lowercase alphanumerics only, so
/// "1099-B" matches "Schwab_1099b_2026.pdf".
pub fn norm(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entity(id: &str, name: &str) -> Entity {
        Entity {
            id: id.into(),
            name: name.into(),
            kind: "brokerage".into(),
            expected_forms: vec![],
            aliases: vec![],
            exclude_tokens: vec![],
            status: "active".into(),
            years_seen: vec![],
            source_cli: None,
            source_profile: None,
            former_source_profiles: Vec::new(),
            notes: None,
            ein: None,
            owner: None,
            taxpayer_share: None,
            property: None,
            account: None,
        }
    }

    /// One rule for filing and renaming: what the batch confirms, what turns
    /// received, what stays pending — and what another entity loses when a
    /// rename moves the name that confirmed its form.
    #[test]
    fn checklist_effect_reports_gains_pending_and_losses() {
        let mut clinic = entity("sample-clinic", "Sample Clinic");
        clinic.expected_forms = vec!["receipt".into(), "1098".into()];
        let mut broker = entity("acme-brokerage", "Acme Brokerage");
        broker.expected_forms = vec!["1099-B".into()];
        let all = [clinic.clone(), broker.clone()];
        let s = |v: &[&str]| v.iter().map(|p| p.to_string()).collect::<Vec<_>>();

        // filing: the tree only grows
        let before = s(&["Acme Brokerage/stmt-1099-B.pdf"]);
        let batch = s(&["Sample Clinic/2026_receipt_sample-clinic_scan.pdf"]);
        let after = [before.clone(), batch.clone()].concat();
        let fx = checklist_effect(&all, &clinic, &before, &after, &batch);
        assert!(fx.claimed && fx.received);
        assert_eq!(fx.confirms, ["receipt"]);
        assert_eq!(fx.newly, ["receipt"]);
        assert_eq!(fx.pending, ["1098"]);
        assert!(fx.lost.is_empty());

        // a second receipt confirms again but is not newly received
        let fx = checklist_effect(&all, &clinic, &after, &after, &batch);
        assert_eq!(fx.confirms, ["receipt"]);
        assert!(fx.newly.is_empty());

        // renaming the brokerage statement away takes its 1099-B with it
        let moved = s(&["Medical/2026_receipt_sample-clinic_stmt-1099-B.pdf"]);
        let fx = checklist_effect(&all, &clinic, &before, &moved, &moved);
        assert_eq!(fx.newly, ["receipt"]);
        assert_eq!(
            fx.lost,
            [("acme-brokerage".to_string(), "1099-B".to_string())]
        );

        // a name confirming nothing is claimed but not received
        let vague = s(&["Sample Clinic/scan.pdf"]);
        let fx = checklist_effect(&all, &clinic, &[], &vague, &vague);
        assert!(fx.claimed && !fx.received);
        assert_eq!(fx.pending, ["receipt", "1098"]);
    }

    /// Ready to close = winding-down, expecting forms, and every one
    /// received. Expecting nothing proves nothing; a missing form or another
    /// status is not ready.
    #[test]
    fn ready_to_close_needs_winding_down_and_every_expected_form() {
        let files = vec!["brokerage/schwab/Schwab_1099-B_2026.pdf".to_string()];
        let mut e = entity("schwab", "Schwab");
        e.status = "winding-down".into();
        e.expected_forms = vec!["1099-B".into()];
        assert!(close_out_candidate(&e));
        assert!(ready_to_close(&e, &files));
        assert!(!ready_to_close(&e, &[]), "the form is missing");
        e.expected_forms.push("1099-DIV".into());
        assert!(!ready_to_close(&e, &files), "one of two received");

        let mut bare = entity("schwab", "Schwab");
        bare.status = "winding-down".into();
        assert!(!close_out_candidate(&bare));
        assert!(!ready_to_close(&bare, &files), "expecting nothing");

        let mut active = entity("schwab", "Schwab");
        active.expected_forms = vec!["1099-B".into()];
        assert!(!close_out_candidate(&active));
        assert!(!ready_to_close(&active, &files));
    }

    /// A CLI's status is the most active among the entities linking it;
    /// an unlinked CLI has none; an unknown string reads as active.
    #[test]
    fn cli_status_is_the_most_active_linking_entity() {
        let mut a = entity("a", "A");
        a.source_cli = Some(" schw ".into());
        a.status = "closed".into();
        let mut b = entity("b", "B");
        b.source_cli = Some("schw".into());
        b.status = "winding-down".into();
        assert_eq!(
            cli_status(&[a.clone(), b.clone()], "schw"),
            Some(EntityStatus::WindingDown)
        );
        b.status = "bogus".into();
        assert_eq!(
            cli_status(&[a.clone(), b], "schw"),
            Some(EntityStatus::Active)
        );
        assert_eq!(cli_status(&[a.clone()], "schw"), Some(EntityStatus::Closed));
        assert_eq!(cli_status(&[a], "rhd"), None);
    }

    /// The per-entity knobs. `aliases`: what the tree calls this payer — a
    /// whole component or whole token, never a substring, never pruned.
    /// `exclude_tokens`: words of its own name that must not claim alone.
    #[test]
    fn aliases_and_exclude_tokens_are_the_per_entity_knobs() {
        let mut bank = entity("test-savings-bank", "Test Savings Bank");
        assert!(!entity_matches(&bank, "Banking/TSB/2026_1099-INT.pdf"));
        bank.aliases = vec!["TSB".into(), "Savings Nickname".into()];
        assert!(
            entity_matches(&bank, "Banking/TSB/2026_1099-INT.pdf"),
            "alias as a folder"
        );
        assert!(
            entity_matches(&bank, "2026_1099-INT_tsb-stmt.pdf"),
            "alias as a whole token"
        );
        assert!(
            entity_matches(&bank, "Savings Nickname/2026_stmt.pdf"),
            "multi-word alias as a folder"
        );
        assert!(
            !entity_matches(&bank, "Banking/TSBX/2026_stmt.pdf"),
            "never a substring"
        );
        // "test" is a ≥ 4-char word of the name, so a sibling "Test ..."
        // folder over-claims — until the owner excludes it.
        assert!(entity_matches(&bank, "Test Employer/2026_W-2.pdf"));
        bank.exclude_tokens = vec!["Test".into()];
        assert!(!entity_matches(&bank, "Test Employer/2026_W-2.pdf"));
        // exclusions never touch the exact rule or the aliases
        assert!(entity_matches(&bank, "Test Savings Bank/2026_stmt.pdf"));
        assert!(entity_matches(&bank, "TSB/2026_stmt.pdf"));
        // the words an exclusion can name are exactly the fragment rule's own
        let words = derived_words(&bank);
        for w in ["test", "savings", "bank", "testsavingsbank"] {
            assert!(words.contains(&w.to_string()), "{w} in {words:?}");
        }
        assert!(!words.contains(&"repairs".to_string()));
        // a short alias is the owner's word: it claims as a token at any length
        let mut m1 = entity("m1-finance", "M1 Finance");
        assert!(!entity_matches(&m1, "Investments/M1-2026-1099.pdf"));
        m1.aliases = vec!["M1".into()];
        assert!(entity_matches(&m1, "Investments/M1-2026-1099.pdf"));
        assert!(entity_matches(&m1, "2026_1099_m1-stmt.pdf"));
        assert!(
            !entity_matches(&m1, "Investments/M10-2026.pdf"),
            "never a prefix"
        );
    }

    /// A dummy EIN of one repeated digit (tests/fixtures/README.md).
    fn dummy_ein(d: char) -> String {
        format!("{}-{}", d.to_string().repeat(2), d.to_string().repeat(7))
    }

    #[test]
    fn eins_parse_to_the_hyphenated_form() {
        let ein = dummy_ein('0');
        assert_eq!(parse_ein(&ein).unwrap(), ein);
        assert_eq!(
            parse_ein(&format!(" {} ", ein.replace('-', ""))).unwrap(),
            ein
        );
        for bad in [
            "",
            "0000000",
            "0000000000",
            "000-000000",
            "00--0000000",
            "00-000000a",
        ] {
            assert!(parse_ein(bad).is_err(), "{bad:?}");
        }
    }

    /// P66: the EIN is the identity a renamed entity keeps — commands find
    /// the record by it, and a path component that is the EIN claims files.
    #[test]
    fn the_ein_finds_and_claims_an_entity() {
        let mut bank = entity("test-bank", "Test Bank");
        bank.ein = Some(dummy_ein('1'));
        let other = entity("example-co", "Example Co");
        let all = [other, bank.clone()];
        assert_eq!(find_entity(&all, "test-bank").unwrap().id, "test-bank");
        assert_eq!(find_entity(&all, &dummy_ein('1')).unwrap().id, "test-bank");
        assert_eq!(
            find_entity(&all, &dummy_ein('1').replace('-', ""))
                .unwrap()
                .id,
            "test-bank"
        );
        assert!(find_entity(&all, &dummy_ein('2')).is_none());
        assert_eq!(
            ein_holder(&all, &dummy_ein('1'), "example-co").unwrap().id,
            "test-bank"
        );
        assert!(ein_holder(&all, &dummy_ein('1'), "test-bank").is_none());

        let bare = dummy_ein('1').replace('-', "");
        assert!(entity_matches(
            &bank,
            &format!("Renamed Issuer/{}/stmt.pdf", dummy_ein('1'))
        ));
        assert!(entity_matches(
            &bank,
            &format!("2026_1099-INT_{bare}_stmt.pdf")
        ));
        // Whole components only: a longer number is not the EIN.
        assert!(!entity_matches(&bank, &format!("Misc/{bare}9.pdf")));
        assert!(!entity_matches(
            &entity("x-co", "X Co"),
            &format!("{bare}/a.pdf")
        ));
    }

    #[test]
    fn slug_basic() {
        assert_eq!(slug("Charles Schwab"), "charles-schwab");
        assert_eq!(
            slug("Example Loan Services, LLC"),
            "example-loan-services-llc"
        );
        assert_eq!(slug("  --Weird__Name!  "), "weird-name");
    }

    #[test]
    fn norm_matches_across_separators() {
        assert_eq!(norm("1099-B"), "1099b");
        assert!(norm("Schwab_1099b_2026.pdf").contains(&norm("1099-B")));
        assert!(!norm("Schwab_1099div.pdf").contains(&norm("1099-B")));
    }

    #[test]
    fn entity_matching_over_real_tree_shapes() {
        let schwab = entity("charles-schwab", "Charles Schwab");
        assert!(entity_matches(&schwab, "Charles Schwab/stmt.pdf"));
        assert!(entity_matches(&schwab, "Investments/Schwab/2026_1099.pdf"));
        assert!(entity_matches(
            &schwab,
            "Investments/2026_1099_charles-schwab.pdf"
        ));
        assert!(!entity_matches(&schwab, "Robinhood/2026_1099.pdf"));
        assert!(!entity_matches(&schwab, "Employment/W2_2026_acme.pdf"));
    }

    /// Whole tokens, never substrings — the two over-claim shapes this rule
    /// replaced: a short id inside a longer folder word, and a business-kind
    /// name word shared with a category folder and another entity.
    #[test]
    fn entity_matching_is_whole_token_not_substring() {
        let irs = entity("irs", "IRS");
        assert!(!entity_matches(
            &irs,
            "Rental Property/Repairs/2026_receipt_tpm_x.pdf"
        ));
        assert!(entity_matches(&irs, "IRS/2026_notice_cp2000.pdf"));
        assert!(entity_matches(&irs, "2026_notice_irs_letter.pdf"));

        let tpm = entity("test-property-maintenance", "Test Property Maintenance");
        let rpm = entity(
            "example-rpm-alpha",
            "Example Real Property Management Alpha",
        );
        let pest = "Rental Property/Pest Control/2026-01-13_TestPestCo_123.45-report.pdf";
        assert!(
            !entity_matches(&tpm, pest),
            "generic 'property' must not claim the rental tree"
        );
        assert!(!entity_matches(&rpm, pest));
        let filed = "Rental Property/Repairs/2026_receipt_test-property-maintenance_job1_v1.pdf";
        assert!(
            entity_matches(&tpm, filed),
            "the canonical id field claims it"
        );
        assert!(!entity_matches(&rpm, filed));
        // A distinctive whole word still claims a folder, as before.
        let m1 = entity("m1-finance", "M1 Finance");
        assert!(entity_matches(&m1, "M1 Finance/2026_1099.pdf"));
        assert!(
            !entity_matches(&m1, "Investments/Finance Notes/x.pdf"),
            "'finance' is a business-kind word; only the display name or id claims"
        );
    }

    #[test]
    fn canonical_filename_follows_the_convention() {
        // [TaxYear]_[DocType]_[Source]_[Details]_[original].ext
        let brokerage = entity("test-brokerage", "Test Brokerage");
        assert_eq!(
            canonical_filename(
                2026,
                "1099-B",
                &brokerage,
                Some("consolidated"),
                "stmt123.pdf"
            ),
            "2026_1099-B_test-brokerage_consolidated_stmt123.pdf"
        );
        // details are optional
        let employer = entity("test-employer", "Test Employer");
        assert_eq!(
            canonical_filename(2026, "W-2", &employer, None, "scan.pdf"),
            "2026_W-2_test-employer_scan.pdf"
        );
        // separators in inputs collapse; the original keeps its own shape
        let servicer = entity("test-servicer", "Test Servicer");
        assert_eq!(
            canonical_filename(2026, "1098", &servicer, Some("Q3 payment"), "doc 1.pdf"),
            "2026_1098_test-servicer_Q3-payment_doc 1.pdf"
        );
        // a path as `original` contributes only its basename
        let market = entity("test-market", "Test Market");
        assert_eq!(
            canonical_filename(2026, "1095-A", &market, None, "a/b/form.pdf"),
            "2026_1095-A_test-market_form.pdf"
        );
    }

    #[test]
    fn canonical_filename_does_not_stack_prefixes() {
        let brokerage = entity("test-brokerage", "Test Brokerage");
        let once = canonical_filename(2026, "1099-B", &brokerage, None, "stmt.pdf");
        assert_eq!(
            canonical_filename(2026, "1099-B", &brokerage, None, &once),
            once,
            "re-filing an already-canonical name must not prefix it twice"
        );
        // ...but a different year/form/entity is a genuinely new prefix
        assert_eq!(
            canonical_filename(2027, "1099-B", &brokerage, None, &once),
            format!("2027_1099-B_test-brokerage_{once}")
        );
        assert_eq!(
            canonical_filename(2026, "1099-DIV", &brokerage, None, &once),
            format!("2026_1099-DIV_test-brokerage_{once}")
        );
        // ...and an explicit --details ALWAYS distinguishes, even for an
        // already-canonical name — otherwise the no-overwrite path's advice
        // ("distinguish this one with --details") would be a dead end.
        let distinct = canonical_filename(2026, "1099-B", &brokerage, Some("copy2"), &once);
        assert_ne!(distinct, once);
        assert!(distinct.contains("copy2"));
    }

    /// Under-claim guard: an acronym id has no ≥ 4-char word and must still
    /// claim by whole token — hand-filed shapes, not only the canonical name.
    #[test]
    fn acronym_entities_claim_by_whole_token() {
        let irs = entity("irs", "IRS");
        assert!(entity_matches(&irs, "IRS Correspondence/2026_notice.pdf"));
        assert!(entity_matches(&irs, "2026_notice_irs-letter.pdf"));
        let tpl = entity("tpl", "Test Power & Light");
        assert!(entity_matches(&tpl, "Utilities/TPL-2026-bill.pdf"));
        // ...never as a substring, and never a token under 3 chars
        assert!(!entity_matches(
            &irs,
            "Rental Property/Repairs/2026_receipt.pdf"
        ));
        let m1 = entity("m1-finance", "M1 Finance");
        assert!(!entity_matches(
            &m1,
            "Investments/M1 Statements/2026_1099.pdf"
        ));
        // a legal-form suffix in the id is a kind word, not a claim
        let servicer = entity("test-loan-services-llc", "Test Loan Services, LLC");
        assert!(!entity_matches(&servicer, "Other LLC/2026_stmt.pdf"));
        assert!(entity_matches(&servicer, "Test/2026_1098.pdf"));
    }

    /// The renamer and the checklist share one exact-match rule over one
    /// name set: a filename that carries the id only as a SUBSTRING of a
    /// longer field is not canonical, so it gains the prefix — and the
    /// prefixed name is claimed; a filename that already names the entity by
    /// any name the checklist accepts (id, display name, alias) is left alone.
    #[test]
    fn already_canonical_is_whole_component_like_the_checklist() {
        let irs = entity("irs", "IRS");
        let original = "2026_receipt_repairs-invoice.pdf";
        assert!(
            !entity_matches(&irs, original),
            "'irs' inside 'repairs' is not a claim"
        );
        let named = canonical_filename(2026, "receipt", &irs, None, original);
        assert_eq!(named, format!("2026_receipt_irs_{original}"));
        assert!(entity_matches(&irs, &named));
        // A genuinely canonical name is left alone — and is claimed, even
        // when filed under a folder that does not name the entity.
        assert_eq!(
            canonical_filename(2026, "receipt", &irs, None, &named),
            named
        );
        assert!(entity_matches(
            &irs,
            &Store::filed_rel(2026, "Repairs", &named)
        ));
        // The same name set on both sides: a file the tree already names by
        // an alias (or the display name) is claimed AND recognized as
        // canonical, so it never gains a second prefix.
        let mut bank = entity("test-savings-bank", "Test Savings Bank");
        bank.aliases = vec!["TSB".into()];
        for already in [
            "2026_1099_tsb_stmt.pdf",
            "2026_1099_Test Savings Bank_stmt.pdf",
        ] {
            assert!(entity_matches(&bank, already));
            assert_eq!(
                canonical_filename(2026, "1099", &bank, None, already),
                already
            );
        }
        // ...while a name that only LOOKS like it (a substring) is prefixed.
        assert_eq!(
            canonical_filename(2026, "1099", &bank, None, "2026_1099_tsbx_stmt.pdf"),
            "2026_1099_test-savings-bank_2026_1099_tsbx_stmt.pdf"
        );
    }

    #[test]
    fn canonical_name_is_claimed_by_its_entity_and_form() {
        // The whole point of the rename: the checklist must see it.
        let e = entity("test-brokerage", "Test Brokerage");
        let name = canonical_filename(2026, "1099-B", &e, None, "download.pdf");
        let rel = Store::filed_rel(2026, "Medical", &name);
        assert_eq!(rel, format!("2026/Medical/{name}"));
        // even filed under an unrelated folder, the filename carries both
        assert!(entity_matches(&e, &rel));
        assert!(file_matches_form(&rel, "1099-B"));
        // the component rule strips financial-export extensions too
        assert!(entity_matches(
            &e,
            "Investments/2026_1099_test-brokerage.ofx"
        ));
        assert!(entity_matches(
            &e,
            "Investments/2026_1099_test-brokerage.txf"
        ));
    }

    #[test]
    fn form_matching_is_filename_only() {
        assert!(file_matches_form(
            "Schwab/2026_1099-B_consolidated.pdf",
            "1099-B"
        ));
        assert!(file_matches_form(
            "Robinhood/2026_1099_Consolidated.pdf",
            "1099"
        ));
        assert!(!file_matches_form("1099-B Stuff/summary.pdf", "1099-B"));
    }

    /// A share is a percent strictly between 0 and 100, stored canonical;
    /// 0 and 100 point at the single-owner spellings.
    #[test]
    fn a_share_is_a_percent_strictly_inside_zero_and_one_hundred() {
        assert_eq!(parse_share("60").unwrap(), "60");
        assert_eq!(parse_share(" 62.50% ").unwrap(), "62.5");
        assert_eq!(parse_share("0.0001").unwrap(), "0.0001");
        for bad in ["0", "100", "-5", "150", "abc", "", "33.33333"] {
            assert!(parse_share(bad).is_err(), "{bad}");
        }
        assert!(parse_share("100").unwrap_err().contains("--owner taxpayer"));
    }

    /// The taxpayer's fraction per owner, and a CLI's attribution across
    /// the entities linking it: agreeing or unattributed siblings route,
    /// disagreeing ones (or a corrupt share) are a conflict.
    #[test]
    fn owners_resolve_to_a_taxpayer_fraction_per_cli() {
        let owned = |id: &str, cli: &str, owner: Option<Owner>, share: Option<&str>| {
            let mut e = entity(id, id);
            e.source_cli = Some(cli.into());
            e.owner = owner;
            e.taxpayer_share = share.map(str::to_string);
            e
        };
        let frac = |e: &Entity| taxpayer_fraction(e).unwrap().map(|r| r.millionths());
        assert_eq!(frac(&owned("a", "x", None, None)), None);
        assert_eq!(
            frac(&owned("a", "x", Some(Owner::Taxpayer), None)),
            Some(1_000_000)
        );
        assert_eq!(frac(&owned("a", "x", Some(Owner::Spouse), None)), Some(0));
        assert_eq!(
            frac(&owned("a", "x", Some(Owner::Joint), None)),
            Some(500_000)
        );
        assert_eq!(
            frac(&owned("a", "x", Some(Owner::Joint), Some("62.5"))),
            Some(625_000)
        );
        assert!(taxpayer_fraction(&owned("a", "x", Some(Owner::Joint), Some("nope"))).is_err());

        let ents = [
            owned("a", "x", Some(Owner::Spouse), None),
            owned("b", "x", None, None),
            owned("c", "y", Some(Owner::Taxpayer), None),
            owned("d", "y", Some(Owner::Spouse), None),
        ];
        assert_eq!(
            cli_owner(&ents, "x"),
            CliOwner::Fraction(Rate::from_millionths(0))
        );
        assert!(matches!(cli_owner(&ents, "y"), CliOwner::Conflict(m) if m.contains("c, d")));
        assert_eq!(cli_owner(&ents, "z"), CliOwner::Unattributed);

        // Absent when unset: an unattributed registry file is unchanged.
        let plain = serde_json::to_value(entity("a", "A")).unwrap();
        assert!(plain.get("owner").is_none() && plain.get("taxpayer_share").is_none());
        let joint = serde_json::to_value(owned("a", "x", Some(Owner::Joint), Some("60"))).unwrap();
        assert_eq!(
            (&joint["owner"], &joint["taxpayer_share"]),
            (&serde_json::json!("joint"), &serde_json::json!("60"))
        );
    }

    /// One key rule: spellings differing only in case and punctuation are
    /// one group, and a value with no letter or digit is no key at all — it
    /// never switches the household onto the keyed fill.
    #[test]
    fn property_keys_follow_one_identity_rule() {
        let keyed = |id: &str, key: &str| {
            let mut e = entity(id, id);
            e.property = Some(key.into());
            e
        };
        let entities = [
            keyed("a", "12 Oak St."),
            keyed("b", "12 oak st"),
            keyed("c", "--"),
            keyed("d", "Elm"),
        ];
        assert_eq!(property_keys(&entities), ["12 Oak St.", "Elm"]);
        assert!(entities[1].has_property("12 OAK ST"));
        assert!(entities[2].property_key().is_none());
        assert!(!entities[2].has_property("--"));
        assert!(property_keys(&[keyed("x", " # ")]).is_empty());
    }

    #[test]
    fn a_registry_under_another_schema_is_refused() {
        let store = |files: &[(&str, &str)]| {
            Store::new(Backend::new(crate::drive::MemoryRoot::new(
                files.iter().map(|(k, v)| (k.to_string(), v.to_string())),
            )))
        };
        let v2 = store(&[(
            ENTITIES_FILE,
            r#"{"schema": "tax-entities/v2", "entities": []}"#,
        )]);
        let err = v2.load_entities().unwrap_err().to_string();
        assert!(
            err.contains("`tax-entities/v2`, expected `tax-entities/v1`"),
            "{err}"
        );
        let ok = store(&[(
            ENTITIES_FILE,
            r#"{"schema": "tax-entities/v1", "entities": []}"#,
        )]);
        assert!(ok.load_entities().unwrap().is_empty());
        let skips = store(&[(CHECKLIST_FILE, r#"{"schema": "tax-checklist-records/v9"}"#)]);
        assert!(skips.load_skips().is_err());
    }
}
