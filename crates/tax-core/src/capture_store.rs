//! The ONE envelope-store mechanism the capture kinds share — positions,
//! trades, income, rental ledgers each hold a provider's DTOs verbatim in
//! a self-describing (`schema`-tagged) JSON envelope, which the collector
//! writes and tax-core only reads back, with the same rules: a
//! file that exists but cannot be read back is **torn** (named, never
//! silently skipped — a household aggregate derived around a missing
//! provider understates), and so is a file under another version of the
//! reader's own schema (a collector a version ahead); a parseable file under
//! an unrelated schema is not ours to judge and is skipped. Each kind keeps its own layout (`dir`),
//! schema, assembly, and readers; only the boilerplate lives here (invariant
//! #3: the fourth copy was the promotion signal).

use std::collections::BTreeMap;

use crate::error::CliError;
use serde_json::{json, Value};

use crate::store::{
    current_profile, login_entity, named_profiles, source_profile, Entity, EntityStatus, Store,
};

/// One file of a capture store's year directory: a correctly-tagged
/// envelope, or a torn file that names its provider (the filename) so the
/// reader can refuse around it loudly.
pub enum CaptureFile {
    Snapshot(Value),
    Torn {
        provider: String,
    },
    /// A sound capture of a login that the registry does not link: it was read
    /// with another profile than the one named now. Neither absent nor torn: it
    /// is not read as this login's, and nothing writes over it. `why` names both
    /// profiles, the file and the fix.
    OtherLogin {
        provider: String,
        recorded: String,
        why: String,
    },
}

/// A capture a reader leaves out: the provider, and why when it is another
/// login's. It reads as the provider's name wherever one is compared, and
/// shows the reason wherever it is printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unread {
    pub provider: String,
    /// The profile it records, and the whole sentence.
    pub other_login: Option<(String, String)>,
}

impl std::ops::Deref for Unread {
    type Target = str;
    fn deref(&self) -> &str {
        &self.provider
    }
}

/// A torn file of `provider`'s.
impl From<&str> for Unread {
    fn from(provider: &str) -> Self {
        Unread {
            provider: provider.to_string(),
            other_login: None,
        }
    }
}

impl std::fmt::Display for Unread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.other_login {
            None => f.write_str(&self.provider),
            Some((_, why)) => write!(f, "{} ({why})", self.provider),
        }
    }
}

/// `"a, b"`, each with its reason.
pub fn joined(unread: &[Unread]) -> String {
    let all: Vec<String> = unread.iter().map(ToString::to_string).collect();
    all.join(", ")
}

/// Why `capture` (the file `rel`) is not this household's linked login:
/// `None` when it counts. One with no profile recorded counts, as does every
/// capture while no linking entity names a profile.
fn other_login(entities: &[Entity], capture: &Value, rel: &str) -> Option<String> {
    let cli = capture.get("provider").and_then(Value::as_str)?;
    let recorded = profile_of(capture)?;
    let named = named_profiles(entities, cli);
    if named.is_empty() || current_profile(entities, cli, recorded).is_some() {
        return None;
    }
    Some(other_login_text(
        entities,
        cli,
        rel,
        recorded,
        Some(named[0]),
    ))
}

/// The one sentence about a file of another login than `now`'s. Where a linked
/// entity has that login the file is good, stays and counts: the provider may not
/// serve what is in it again. So the way to the other login's figures says what it
/// costs.
pub fn other_login_text(
    entities: &[Entity],
    cli: &str,
    rel: &str,
    recorded: &str,
    now: Option<&str>,
) -> String {
    if let Some(theirs) = current_profile(entities, cli, recorded) {
        let id = login_entity(entities, cli, theirs).map_or("<id>", |e| e.id.as_str());
        let way = match now {
            Some(now) => format!(
                "If `{now}` had anything at this provider {when}, it is not in this file. Only if \
                 the figures {when} should be those of `{now}` instead of those of `{id}`, move \
                 the file to `{}`, where nothing reads it: those of `{id}` then stop counting{}, \
                 and the next pull captures `{now}`",
                replaced_path(rel, recorded),
                if rel.starts_with(crate::trades::DIR) {
                    ", and so do the lots that the basis of later years' sales is worked out from"
                } else {
                    ""
                },
                when = when(rel)
            ),
            None => "Name the profile of `{cli}` that is to be read".replace("{cli}", cli),
        };
        return format!(
            "{rel} is of profile `{recorded}` of `{cli}`, the login of `{id}`; it stays as it is \
             and goes on counting. {way}"
        );
    }
    let fix = match now {
        Some(now) => format!(
            "if it is the same login under a new name, run `tax entities update <id> \
             --source-profile {now} --same-login={recorded}`; if not, move the file away to keep it"
        ),
        None => "name the profile again, or move the file away to keep it".to_string(),
    };
    format!(
        "{rel} was read with {} of `{cli}`, and it is now read with {} — {fix}",
        profile_label(Some(recorded)),
        profile_label(now)
    )
}

/// The time a file is of, in words: `in 2026`, or `on` its day.
fn when(rel: &str) -> String {
    match rel.split('/').nth(1) {
        Some(year) if year.len() == 4 => format!("in {year}"),
        Some(day) if crate::core::time::iso_days(day).is_some() => format!("on {day}"),
        _ => "then".to_string(),
    }
}

/// What a capture was before another login's took its place, by its old path. No
/// reader lists it.
pub const REPLACED_DIR: &str = "replaced";

fn replaced_path(rel: &str, recorded: &str) -> String {
    let stem = rel.strip_suffix(".json").unwrap_or(rel);
    format!("{REPLACED_DIR}/{stem}.{recorded}.json")
}

/// The closed entity whose login `recorded` is at `cli`, when no open one has it and
/// an open one has `now`: the login was replaced by `now`'s.
fn replaced_login<'a>(
    entities: &'a [Entity],
    cli: &str,
    recorded: &str,
    now: Option<&str>,
) -> Option<&'a Entity> {
    let theirs = current_profile(entities, cli, recorded)?;
    let open = |profile: &str| {
        entities.iter().any(|e| {
            e.linked_cli() == Some(cli)
                && e.linked_profile() == Some(profile)
                && e.lifecycle() != EntityStatus::Closed
        })
    };
    (now.is_some_and(open) && !open(theirs)).then(|| login_entity(entities, cli, theirs))?
}

/// Turn each sound capture of another login into [`CaptureFile::OtherLogin`],
/// and record why in the store's notes ([`Store::take_notes`]). The registry is
/// read only when a capture records a profile at all.
fn settle(store: &Store, files: Vec<(String, CaptureFile)>) -> Result<Vec<CaptureFile>, CliError> {
    let recorded =
        |f: &CaptureFile| matches!(f, CaptureFile::Snapshot(s) if profile_of(s).is_some());
    if !files.iter().any(|(_, f)| recorded(f)) {
        return Ok(files.into_iter().map(|(_, f)| f).collect());
    }
    let entities = store.load_entities()?;
    Ok(files
        .into_iter()
        .map(|(rel, file)| match file {
            CaptureFile::Snapshot(snap) => match other_login(&entities, &snap, &rel) {
                Some(why) => {
                    store.note(why.clone());
                    CaptureFile::OtherLogin {
                        provider: snap["provider"].as_str().unwrap_or_default().to_string(),
                        recorded: profile_of(&snap).unwrap_or_default().to_string(),
                        why,
                    }
                }
                None => CaptureFile::Snapshot(snap),
            },
            other => other,
        })
        .collect())
}

/// [`settle`] for snapshots read by their own path (positions): another login's
/// is left out, and of two logins' dated snapshots of one CLI only the newest
/// one's stay, so one person's never stands in for the other's. Each one left
/// out is recorded, with why, in the store's notes ([`Store::take_notes`]), since
/// a left-out snapshot reads as no snapshot.
pub fn one_login(
    store: &Store,
    read: Vec<(String, Option<Value>)>,
) -> Result<Vec<Option<Value>>, CliError> {
    if !read
        .iter()
        .any(|(_, s)| s.as_ref().and_then(profile_of).is_some())
    {
        return Ok(read.into_iter().map(|(_, s)| s).collect());
    }
    let entities = store.load_entities()?;
    let mut out: Vec<Option<Value>> = Vec::new();
    let mut rels: Vec<String> = Vec::new();
    for (rel, snap) in read {
        out.push(snap.filter(|s| match other_login(&entities, s, &rel) {
            Some(why) => {
                store.note(why);
                false
            }
            None => true,
        }));
        rels.push(rel);
    }
    let login = |s: &Value| -> Option<(String, String)> {
        let cli = s.get("provider").and_then(Value::as_str)?;
        let now = current_profile(&entities, cli, profile_of(s)?)?;
        Some((cli.to_string(), now.to_string()))
    };
    let mut newest: BTreeMap<String, (String, String)> = BTreeMap::new();
    for s in out.iter().flatten() {
        if let Some((cli, now)) = login(s) {
            let at = as_of(s).unwrap_or_default().to_string();
            let held = newest
                .entry(cli)
                .or_insert_with(|| (at.clone(), now.clone()));
            if at > held.0 {
                *held = (at, now);
            }
        }
    }
    for (slot, rel) in out.iter_mut().zip(&rels) {
        let other = slot
            .as_ref()
            .and_then(&login)
            .filter(|(cli, now)| &newest[cli].1 != now);
        if let Some((cli, now)) = other {
            store.note(format!(
                "{rel} is of the login `{now}` of `{cli}`, and a newer snapshot of `{cli}` is \
                 of `{}`; it is left out so one login's holdings never stand in for the other's",
                newest[&cli].1
            ));
            *slot = None;
        }
    }
    Ok(out)
}

/// A file by year that holds a closed entity's login, where pulls read another one
/// now: anything the open login had in that year is in no figure. Whether it had, no
/// file says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missing {
    pub rel: String,
    pub cli: String,
    pub recorded: String,
    /// The closed entity.
    pub id: String,
    /// The profile pulls read now.
    pub now: String,
}

/// The stores by year whose files stay one login's.
const BY_YEAR: [&str; 5] = [
    crate::trades::DIR,
    crate::income::DIR,
    "transactions", // the predecessor's `deductions::TXN_DIR`
    crate::rental::DIR,
    crate::paystubs::DIR,
];

/// The files of `year` (of every stored one for `None`) that are [`Missing`] the open
/// login. The year of `today` is one, since the open login is read now, and so is the
/// year before it: its return is prepared now, and the file itself keeps out most of
/// what would show the open login there. An earlier one is the closed login's alone,
/// and complete, unless the open login is known to have been there ([`first_year`]). A pull names the file it refuses whatever the year:
/// that one was asked for. Reads nothing while no login was replaced.
pub fn missing(
    store: &Store,
    entities: &[Entity],
    year: Option<u16>,
    today: &str,
) -> Result<Vec<Missing>, CliError> {
    let present: u16 = today
        .get(..4)
        .and_then(|y| y.parse().ok())
        .ok_or_else(|| CliError::Other(format!("`{today}` is no date")))?;
    let mut out = Vec::new();
    let mut clis: Vec<&str> = entities.iter().filter_map(|e| e.linked_cli()).collect();
    clis.sort_unstable();
    clis.dedup();
    for cli in clis {
        let source = source_profile(entities, cli);
        let Some(now) = source.name() else { continue };
        if !entities
            .iter()
            .any(|e| e.linked_cli() == Some(cli) && e.linked_profile().is_some_and(|p| p != now))
        {
            continue;
        }
        let mut rels = Vec::new();
        for dir in BY_YEAR {
            let years = match year {
                Some(year) => vec![year],
                None => list_years(store, dir)?.years.into_keys().collect(),
            };
            rels.extend(years.iter().map(|y| format!("{dir}/{y}/{cli}.json")));
        }
        let held = store.backend().read_files(&rels)?;
        let mut found = Vec::new();
        for (rel, text) in rels.into_iter().zip(held) {
            let file = text.and_then(|t| serde_json::from_str::<Value>(&t).ok());
            let Some(recorded) = file.as_ref().and_then(profile_of) else {
                continue;
            };
            if let Some(closed) = replaced_login(entities, cli, recorded, Some(now)) {
                found.push(Missing {
                    rel,
                    cli: cli.to_string(),
                    recorded: recorded.to_string(),
                    id: closed.id.clone(),
                    now: now.to_string(),
                });
            }
        }
        let earlier = |m: &Missing| year_of(&m.rel).filter(|y| y + 1 < present);
        if let Some(last) = found.iter().filter_map(earlier).max() {
            let since = first_year(store, entities, cli, now, last)?;
            found.retain(|m| earlier(m).is_none_or(|y| since.is_some_and(|s| s <= y)));
        }
        out.extend(found);
    }
    Ok(out)
}

/// The year in a capture's path: `trades/2026/…`, `positions/2026-08-18/…`.
fn year_of(rel: &str) -> Option<u16> {
    rel.split('/').nth(1)?.get(..4)?.parse().ok()
}

/// The first year, up to `last`, that the login `now` is known to have been at `cli`:
/// a capture by year, a positions snapshot or a waiting check is recorded under it.
fn first_year(
    store: &Store,
    entities: &[Entity],
    cli: &str,
    now: &str,
    last: u16,
) -> Result<Option<u16>, CliError> {
    let theirs = |profile: &str| current_profile(entities, cli, profile) == Some(now);
    let name = format!("/{cli}.json");
    let mut rels = Vec::new();
    for dir in BY_YEAR.into_iter().chain([crate::positions::DIR]) {
        let files = store.backend().list_files_recursive(dir)?;
        rels.extend(
            files
                .into_iter()
                .map(|f| format!("{dir}/{f}"))
                .filter(|rel| rel.ends_with(&name) && year_of(rel).is_some_and(|y| y <= last)),
        );
    }
    let held = store.backend().read_files(&rels)?;
    let captured = rels.iter().zip(held).filter_map(|(rel, text)| {
        let file: Value = serde_json::from_str(&text?).ok()?;
        profile_of(&file)
            .is_some_and(theirs)
            .then(|| year_of(rel))?
    });
    let waiting = crate::paystubs::all_waiting(store)?
        .into_iter()
        .filter(|w| w.provider == cli && w.stubs > 0 && w.year <= last && theirs(&w.profile))
        .map(|w| w.year);
    Ok(captured.chain(waiting).min())
}

impl Missing {
    /// For `tax doctor`: what can be missing and the way on. A paystub history has none,
    /// since moving it away takes the closed job's wages out of the year.
    pub fn text(&self, entities: &[Entity]) -> String {
        if self.rel.starts_with(crate::paystubs::DIR) {
            return format!(
                "{} is of profile `{}` of `{}`, the login of `{}`; it stays as it is and goes on \
                 counting. If profile `{}` had checks {}, they are counted nowhere, since there \
                 is one history for each CLI and year",
                self.rel,
                self.recorded,
                self.cli,
                self.id,
                self.now,
                when(&self.rel)
            );
        }
        other_login_text(
            entities,
            &self.cli,
            &self.rel,
            &self.recorded,
            Some(&self.now),
        )
    }
}

/// `tax estimate`'s warning for the year, or none: the figures can be understated.
pub fn missing_warning(year: u16, missing: &[Missing]) -> Option<Value> {
    let files: Vec<String> = missing
        .iter()
        .map(|m| format!("{} (of `{}`, not of `{}`)", m.rel, m.id, m.now))
        .collect();
    (!files.is_empty()).then(|| {
        json!({
            "code": "captures_of_a_closed_login",
            "message": format!(
                "the figures of {year} can be understated: these files are of a closed entity's \
                 login, so anything the login read now had then is not in them: {} — if it had \
                 nothing then, nothing is missing; `tax doctor --only source-profiles` has the \
                 rest",
                files.join(", ")
            ),
        })
    })
}

/// Tests only: put one envelope in the data root, returning its display
/// path. Writing captures is the collector's.
#[cfg(test)]
pub fn write(store: &Store, rel: &str, capture: &Value, what: &str) -> Result<String, CliError> {
    let text = serde_json::to_string_pretty(capture)
        .map_err(|e| CliError::Other(format!("serializing the {what}: {e}")))?;
    store.backend().write_file(rel, &(text + "\n"))?;
    Ok(store.backend().display_path(rel))
}

/// List and parse a `<dir>/<year>/<provider>.json` directory: every
/// `schema`-tagged envelope, every torn file named. A missing directory
/// reads as empty (the backend's rule), not an error.
pub fn read_year(
    store: &Store,
    dir: &str,
    year: u16,
    schema: &str,
) -> Result<Vec<CaptureFile>, CliError> {
    read_dir(store, &format!("{dir}/{year}"), schema)
}

/// [`read_year`] over any one directory, for a capture kind not filed by tax
/// year (the rolling spending capture, `spending/<provider>.json`). Only the
/// directory's own `*.json` files are read; a file under an unrelated schema
/// (a rules file beside the captures) is skipped like any foreign file, and
/// one under another version of `schema` is torn ([`capture_file`]). The
/// files are read in one batch ([`crate::drive::Backend::read_files`]).
pub fn read_dir(store: &Store, year_dir: &str, schema: &str) -> Result<Vec<CaptureFile>, CliError> {
    let names: Vec<String> = store
        .backend()
        .list_files_recursive(year_dir)?
        .into_iter()
        .filter(|name| !name.contains('/') && name.ends_with(".json"))
        .collect();
    let rels: Vec<String> = names.iter().map(|n| format!("{year_dir}/{n}")).collect();
    let contents = store.backend().read_files(&rels)?;
    let files = rels
        .into_iter()
        .zip(names.iter().zip(contents))
        .filter_map(|(rel, (name, content))| Some((rel, capture_file(name, content, schema)?)))
        .collect();
    settle(store, files)
}

/// One `<provider>.json` read by name, split as [`read_dir_split`] splits a
/// directory; no file reads as empty. With no listing in front of the read, it
/// answers for the file itself, and a write built on the answer is confirmed
/// against it even when the answer was "no file"
/// ([`crate::cache::CachedRemote::confirm_rewrite`]).
pub fn read_one_split(
    store: &Store,
    rel: &str,
    schema: &str,
) -> Result<(Vec<Value>, Vec<Unread>), CliError> {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let file = store
        .backend()
        .read_file(rel)?
        .and_then(|content| capture_file(name, Some(content), schema));
    split(settle(
        store,
        file.into_iter().map(|f| (rel.to_string(), f)).collect(),
    )?)
}

/// One listed `<provider>.json`'s read: a correctly-tagged envelope, a torn
/// file (gone since the listing, not JSON, or another version of `schema`
/// — [`same_family`] — that this reader cannot read), or `None` for a file
/// under an unrelated schema.
fn capture_file(name: &str, content: Option<String>, schema: &str) -> Option<CaptureFile> {
    let torn = || CaptureFile::Torn {
        provider: name.trim_end_matches(".json").to_string(),
    };
    let Some(content) = content else {
        return Some(torn());
    };
    let Ok(snap) = serde_json::from_str::<Value>(&content) else {
        return Some(torn());
    };
    match snap.get("schema").and_then(Value::as_str) {
        Some(found) if found == schema => Some(CaptureFile::Snapshot(snap)),
        // The collector writes the captures and tax-core reads them, so a
        // collector a version ahead must not leave a provider out unnamed.
        Some(found) if same_family(found, schema) => Some(torn()),
        _ => None,
    }
}

/// Whether `found` is another version of `schema`: the same name before the
/// `/v<N>` suffix (`tax-trades/v2` of `tax-trades/v1`).
pub(crate) fn same_family(found: &str, schema: &str) -> bool {
    let family = |s: &str| s.rsplit_once("/v").map(|(name, _)| name.to_string());
    family(found).is_some() && family(found) == family(schema)
}

/// A `<dir>/<year>/<provider>.json` store's files by year, from ONE
/// recursive listing of `dir` — for a reader that needs several years (the
/// lot history), which [`read_year`] would list one year at a time.
pub struct YearListing {
    dir: String,
    /// year → the year directory's `*.json` names, in listing order.
    years: BTreeMap<u16, Vec<String>>,
}

/// List `dir` once into a [`YearListing`]. A year directory counts only
/// under its canonical name (`2025`, as [`read_year`] would list it), and
/// only its own `*.json` files; a missing `dir` is an empty listing.
pub fn list_years(store: &Store, dir: &str) -> Result<YearListing, CliError> {
    let mut years: BTreeMap<u16, Vec<String>> = BTreeMap::new();
    for rel in store.backend().list_files_recursive(dir)? {
        let Some((year, name)) = rel.split_once('/') else {
            continue;
        };
        let Some(y) = year.parse::<u16>().ok().filter(|y| y.to_string() == year) else {
            continue;
        };
        if name.contains('/') || !name.ends_with(".json") {
            continue;
        }
        years.entry(y).or_default().push(name.to_string());
    }
    Ok(YearListing {
        dir: dir.to_string(),
        years,
    })
}

impl YearListing {
    /// Whether the year directory holds any `*.json` file.
    pub fn has(&self, year: u16) -> bool {
        self.years.contains_key(&year)
    }

    /// The store-relative path of every listed file, in year then listing
    /// order: what [`YearListing::read`] reads when it admits every year.
    pub fn rels(&self) -> Vec<String> {
        self.years
            .iter()
            .flat_map(|(y, names)| names.iter().map(move |n| format!("{}/{y}/{n}", self.dir)))
            .collect()
    }

    /// Every year `keep` admits, read in ONE batch: what [`read_year`]
    /// gives each, keyed by year. A year with no files is absent.
    pub fn read(
        &self,
        store: &Store,
        keep: impl Fn(u16) -> bool,
        schema: &str,
    ) -> Result<BTreeMap<u16, Vec<CaptureFile>>, CliError> {
        let wanted: Vec<(u16, &str)> = self
            .years
            .iter()
            .filter(|(y, _)| keep(**y))
            .flat_map(|(y, names)| names.iter().map(move |n| (*y, n.as_str())))
            .collect();
        let rels: Vec<String> = wanted
            .iter()
            .map(|(y, n)| format!("{}/{y}/{n}", self.dir))
            .collect();
        let contents = store.backend().read_files(&rels)?;
        let mut out: BTreeMap<u16, Vec<CaptureFile>> = BTreeMap::new();
        let mut years: Vec<u16> = Vec::new();
        let mut files: Vec<(String, CaptureFile)> = Vec::new();
        for (((year, name), content), rel) in wanted.into_iter().zip(contents).zip(rels) {
            out.entry(year).or_default();
            if let Some(file) = capture_file(name, content, schema) {
                years.push(year);
                files.push((rel, file));
            }
        }
        for (year, file) in years.into_iter().zip(settle(store, files)?) {
            out.entry(year).or_default().push(file);
        }
        Ok(out)
    }
}

/// [`read_year`] split into `(readable envelopes, torn provider names)` —
/// the shape the fills' `fill_sources` overlay consumes.
pub fn read_year_split(
    store: &Store,
    dir: &str,
    year: u16,
    schema: &str,
) -> Result<(Vec<Value>, Vec<Unread>), CliError> {
    split(read_year(store, dir, year, schema)?)
}

/// [`read_dir`] split into `(readable envelopes, torn provider names)`.
pub fn read_dir_split(
    store: &Store,
    dir: &str,
    schema: &str,
) -> Result<(Vec<Value>, Vec<Unread>), CliError> {
    split(read_dir(store, dir, schema)?)
}

fn split(files: Vec<CaptureFile>) -> Result<(Vec<Value>, Vec<Unread>), CliError> {
    let mut readable = Vec::new();
    let mut torn = Vec::new();
    for file in files {
        match file {
            CaptureFile::Snapshot(snap) => readable.push(snap),
            CaptureFile::Torn { provider } => torn.push(provider.as_str().into()),
            CaptureFile::OtherLogin {
                provider,
                recorded,
                why,
            } => torn.push(Unread {
                provider,
                other_login: Some((recorded, why)),
            }),
        }
    }
    Ok((readable, torn))
}

/// The stored envelope for one provider (the envelope's `provider` key).
pub fn stored_for<'a>(stored: &'a [Value], provider: &str) -> Option<&'a Value> {
    stored
        .iter()
        .find(|s| s.get("provider").and_then(Value::as_str) == Some(provider))
}

/// The profile an envelope was read with (its `profile` key). `None`: read with
/// none named, as every capture from before profiles was.
pub fn profile_of(snapshot: &Value) -> Option<&str> {
    snapshot.get("profile").and_then(Value::as_str)
}

/// A profile in a sentence.
pub fn profile_label(profile: Option<&str>) -> String {
    profile.map_or("no named profile".to_string(), |p| format!("profile `{p}`"))
}

/// An envelope's capture date (its `as_of` key).
pub fn as_of(snapshot: &Value) -> Option<&str> {
    snapshot.get("as_of").and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn household(profiles: &[&str]) -> (tempfile::TempDir, Store) {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(crate::drive::Backend::Mount(tmp.path().to_path_buf()));
        let entities = profiles
            .iter()
            .enumerate()
            .map(|(i, p)| {
                json!({ "id": format!("e{i}"), "name": "Sample", "kind": "brokerage",
                        "source_cli": "vgd", "source_profile": p })
            })
            .map(|e| serde_json::from_value(e).unwrap())
            .collect();
        store.save_entities(entities).unwrap();
        (tmp, store)
    }

    fn capture(profile: Option<&str>, as_of: &str) -> Value {
        let mut c = json!({ "schema": "x/v1", "provider": "vgd", "as_of": as_of });
        if let Some(p) = profile {
            c["profile"] = json!(p);
        }
        c
    }

    /// Of two logins' dated snapshots only the newest one's count, so neither
    /// stands in for the other; one with no profile recorded still does.
    #[test]
    fn dated_snapshots_of_two_logins_are_not_mixed() {
        let (_tmp, store) = household(&["home", "work"]);
        let read = |caps: Vec<Value>| -> Vec<bool> {
            let caps = caps
                .into_iter()
                .map(|c| ("positions/d/vgd.json".to_string(), Some(c)))
                .collect();
            let kept = one_login(&store, caps).unwrap();
            kept.iter().map(Option::is_some).collect()
        };
        let all = vec![
            capture(None, "2026-01-01"),
            capture(Some("home"), "2026-06-01"),
            capture(Some("work"), "2026-12-01"),
            capture(Some("gone"), "2026-12-02"),
        ];
        assert_eq!(read(all), [true, false, true, false]);
    }

    /// A snapshot left out reads as no snapshot, so why it was left out
    /// reaches the caller through the store's notes: the other login's, and
    /// the older of two logins' dated snapshots.
    #[test]
    fn each_left_out_snapshot_is_noted() {
        let (_tmp, store) = household(&["home", "work"]);
        assert!(store.take_notes().is_empty());
        let caps = vec![
            (
                "positions/2026-06-01/vgd.json".to_string(),
                Some(capture(Some("home"), "2026-06-01")),
            ),
            (
                "positions/2026-12-01/vgd.json".to_string(),
                Some(capture(Some("work"), "2026-12-01")),
            ),
            (
                "positions/2026-12-02/vgd.json".to_string(),
                Some(capture(Some("gone"), "2026-12-02")),
            ),
        ];
        one_login(&store, caps.clone()).unwrap();
        let notes = store.take_notes();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(
            notes
                .iter()
                .any(|n| n.starts_with("positions/2026-12-02/vgd.json") && n.contains("`gone`")),
            "{notes:?}"
        );
        assert!(
            notes
                .iter()
                .any(|n| n.starts_with("positions/2026-06-01/vgd.json")
                    && n.contains("newer snapshot of `vgd` is of `work`")),
            "{notes:?}"
        );
        // Taken, they are gone; read twice, each is there once.
        assert!(store.take_notes().is_empty());
        one_login(&store, caps.clone()).unwrap();
        one_login(&store, caps).unwrap();
        assert_eq!(store.take_notes(), notes);
    }

    /// A year directory's capture of another login (trades, income, rental,
    /// paystubs) is an [`CaptureFile::OtherLogin`], and why is noted too.
    #[test]
    fn a_year_directory_capture_of_another_login_is_noted() {
        let (_tmp, store) = household(&["home"]);
        let mut gone = capture(Some("gone"), "2026-12-01");
        gone["schema"] = json!("tax-trades/v1");
        write(&store, "trades/2026/vgd.json", &gone, "capture").unwrap();
        let read = read_dir(&store, "trades/2026", "tax-trades/v1").unwrap();
        let [CaptureFile::OtherLogin { provider, why, .. }] = read.as_slice() else {
            panic!("one capture of another login");
        };
        assert_eq!(provider, "vgd");
        assert_eq!(store.take_notes(), std::slice::from_ref(why));
        assert!(why.starts_with("trades/2026/vgd.json"), "{why}");
    }

    /// Another version of the reader's own schema is torn (named, so the
    /// reader refuses around it); an unrelated schema is not ours and is
    /// skipped.
    #[test]
    fn another_version_of_the_schema_is_torn() {
        let read = |schema: &str| {
            capture_file(
                "vgd.json",
                Some(json!({ "schema": schema, "provider": "vgd" }).to_string()),
                "tax-trades/v1",
            )
        };
        assert!(matches!(
            read("tax-trades/v1"),
            Some(CaptureFile::Snapshot(_))
        ));
        assert!(matches!(
            read("tax-trades/v2"),
            Some(CaptureFile::Torn { provider }) if provider == "vgd"
        ));
        assert!(read("tax-income/v1").is_none());
        assert!(read("tax-trades").is_none());
        assert!(same_family("a/b/v3", "a/b/v1"));
        assert!(!same_family("a/c/v1", "a/b/v1"));
    }

    #[test]
    fn stored_for_and_as_of_read_the_envelope_keys() {
        let stored = vec![
            json!({ "provider": "a", "as_of": "2026-01-02" }),
            json!({ "provider": "b" }),
        ];
        assert_eq!(as_of(stored_for(&stored, "a").unwrap()), Some("2026-01-02"));
        assert_eq!(as_of(stored_for(&stored, "b").unwrap()), None);
        assert!(stored_for(&stored, "c").is_none());
    }
}
