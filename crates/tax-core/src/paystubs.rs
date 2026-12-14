//! The **paystub history**: every `paycheck/v1` stub a pull has read for the
//! tax year, stored VERBATIM (`tax-paystubs/v1`) under
//! `paystubs/<year>/<provider>.json`, one entry per pay date.
//!
//! The payroll provider publishes only the newest check (`insp paystubs
//! get`); its year-to-date block is one point on the year's wage curve. A
//! figure dated by pay date (the MA part-year wages: the pay received while
//! resident) needs the point nearest the date it asks about, so each pull
//! adds its stub here and the history grows one check at a time. The same
//! discipline as the sibling capture stores (`trades.rs`, `income.rs`,
//! `rental.rs`): verbatim DTOs, a self-describing envelope, the shared
//! `capture_store` read/write mechanism.

use crate::error::CliError;
use serde::Serialize;
use serde_json::{json, Value};

use crate::capture_store::{self, Unread};
use crate::store::{
    current_profile, login_entity, login_names, source_profile, Entity, EntityStatus,
    SourceProfile, Store,
};

/// The store directory (`paystubs/<year>/<provider>.json`).
pub const DIR: &str = "paystubs";
/// The envelope schema.
pub const PAYSTUBS_SCHEMA: &str = "tax-paystubs/v1";

pub fn rel(year: u16, provider: &str) -> String {
    format!("{DIR}/{year}/{provider}.json")
}

/// Tests only: put a capture in the data root, returning its display path.
/// Writing captures is the collector's.
#[cfg(test)]
pub fn write(store: &Store, rel: &str, capture: &Value) -> Result<String, CliError> {
    crate::capture_store::write(store, rel, capture, "paystub history")
}

/// The folder of a year's histories.
pub fn year_dir(year: u16) -> String {
    format!("{DIR}/{year}")
}

/// A year's stored history for one provider.
#[derive(Debug, Clone, PartialEq)]
pub enum History {
    /// No file.
    Nothing,
    Held(Value),
    /// The file does not read: the next merge rewrites it from the stub in hand
    /// rather than deriving around it.
    Torn,
    /// The file is sound and another login's: never merged into, never written
    /// over. The text names both profiles, the file and the fix.
    OtherLogin {
        recorded: String,
        why: String,
    },
}

impl History {
    /// The history as the login `names` ([`crate::store::login_names`]) may use it.
    /// A read takes every linked login's for sound, a closed entity's too; a merge
    /// is for one login, so a history recorded under any other name is another's.
    pub fn for_login(
        self,
        entities: &[Entity],
        names: &[String],
        year: u16,
        provider: &str,
    ) -> History {
        match self {
            History::Held(h) => match capture_store::profile_of(&h) {
                Some(recorded) if !names.iter().any(|n| n == recorded) => History::OtherLogin {
                    recorded: recorded.to_string(),
                    why: capture_store::other_login_text(
                        entities,
                        provider,
                        &rel(year, provider),
                        recorded,
                        names.first().map(String::as_str),
                    ),
                },
                _ => History::Held(h),
            },
            other => other,
        }
    }

    /// The history to derive from, if there is one.
    pub fn held(&self) -> Option<&Value> {
        match self {
            History::Held(h) => Some(h),
            History::Nothing | History::Torn | History::OtherLogin { .. } => None,
        }
    }
}

/// The year's stored history for `provider`.
pub fn read(store: &Store, year: u16, provider: &str) -> Result<History, CliError> {
    let (readable, unread) = capture_store::read_year_split(store, DIR, year, PAYSTUBS_SCHEMA)?;
    Ok(held_by(&readable, &unread, provider))
}

/// [`read`] for the merge a pull writes back: the file by name, not through the
/// year's listing. A listing inside its TTL can miss a history another machine
/// just created, and the merge would replace it, with pay dates only that
/// machine read. By name the read finds that history, and when there is none,
/// the write is confirmed against the absence.
pub fn read_to_merge(store: &Store, year: u16, provider: &str) -> Result<History, CliError> {
    let (readable, unread) =
        capture_store::read_one_split(store, &rel(year, provider), PAYSTUBS_SCHEMA)?;
    Ok(held_by(&readable, &unread, provider))
}

fn held_by(readable: &[Value], unread: &[Unread], provider: &str) -> History {
    if let Some(held) = capture_store::stored_for(readable, provider) {
        return History::Held(held.clone());
    }
    match unread.iter().find(|u| u.provider == provider) {
        None => History::Nothing,
        Some(u) => match &u.other_login {
            Some((recorded, why)) => History::OtherLogin {
                recorded: recorded.clone(),
                why: why.clone(),
            },
            None => History::Torn,
        },
    }
}

// ------------------------------------------------- stubs waiting for a login

/// Stubs that no history takes yet: read with a profile that nothing proves is
/// the login of the stored history. The provider serves its newest check alone,
/// so they are kept. A directory and a schema of their own, so no reader of the
/// histories counts their wages.
pub const WAITING_DIR: &str = "paystubs-waiting";
pub const WAITING_SCHEMA: &str = "tax-paystubs-waiting/v1";

pub fn waiting_rel(year: u16, provider: &str, profile: &str) -> String {
    format!("{WAITING_DIR}/{year}/{provider}.{profile}.json")
}

/// The stubs waiting for `profile`, or `None`. A file that does not read is an
/// error: its stubs cannot be read again.
pub fn read_waiting(
    store: &Store,
    year: u16,
    provider: &str,
    profile: &str,
) -> Result<Option<Value>, CliError> {
    let rel = waiting_rel(year, provider, profile);
    let Some(text) = store.backend().read_file(&rel)? else {
        return Ok(None);
    };
    let held: Value = serde_json::from_str(&text)
        .ok()
        .filter(|v: &Value| v.get("schema").and_then(Value::as_str) == Some(WAITING_SCHEMA))
        .ok_or_else(|| {
            CliError::Other(format!(
                "{} does not read; it holds paystubs the provider may not serve again, so \
                 nothing was written over it",
                store.backend().display_path(&rel)
            ))
        })?;
    Ok((!stubs(&held).is_empty()).then_some(held))
}

/// One login's waiting stubs of one year.
pub struct Waiting {
    pub year: u16,
    pub provider: String,
    pub profile: String,
    pub stubs: usize,
}

/// Every file of waiting stubs, for `tax doctor`.
pub fn all_waiting(store: &Store) -> Result<Vec<Waiting>, CliError> {
    let mut out = Vec::new();
    for rel in store.backend().list_files_recursive(WAITING_DIR)? {
        let parts = rel.split_once('/').and_then(|(year, name)| {
            let (provider, profile) = name.strip_suffix(".json")?.split_once('.')?;
            Some((
                year.parse::<u16>().ok()?,
                provider.to_string(),
                profile.to_string(),
            ))
        });
        let Some((year, provider, profile)) = parts else {
            continue;
        };
        if let Some(held) = read_waiting(store, year, &provider, &profile)? {
            out.push(Waiting {
                year,
                provider,
                profile,
                stubs: stubs(&held).len(),
            });
        }
    }
    Ok(out)
}

/// The command that says the waiting stubs and the stored history are one
/// login's; `old` is the profile the history records, when it records one.
pub fn same_login_command(id: &str, profile: &str, old: Option<&str>) -> String {
    let old = old.map(|o| format!("={o}")).unwrap_or_default();
    format!("tax entities update {id} --source-profile {profile} --same-login{old}")
}

fn waiting_with(
    held: Option<&Value>,
    provider: &str,
    profile: &str,
    year: u16,
    as_of: &str,
    stub: &Value,
) -> Option<Value> {
    let mut merged = merge(held, provider, year, as_of, stub)?;
    merged["schema"] = json!(WAITING_SCHEMA);
    merged["profile"] = json!(profile);
    Some(merged)
}

/// Whose login a waiting file is, by the profile it is kept under.
enum Whose<'a> {
    /// The one pulls read now, under its present name or a former one.
    Read(&'a str),
    /// One an entity still links and no pull reads, its present name: a closed
    /// entity's, beside an open one with another login.
    NotRead(&'a str),
    /// An entity links it, and which login pulls read is in doubt.
    InDoubt,
    /// No entity has or had this name.
    Unknown,
}

/// What keeps the checks kept under profile `waiting` out of the year's history,
/// and what merges them: the one text of the pull and of `tax doctor`. `today` (ISO)
/// decides whether a check of that year can still be read ([`may_serve`]).
///
/// It never says to move a history away: one that a linked entity's login has goes on
/// counting, and the provider may not serve what is in it again. It
/// gives no command that would begin a history under a name no entity has.
pub fn why_it_waits(
    entities: &[Entity],
    cli: &str,
    waiting: &str,
    stored: &History,
    year: u16,
    today: &str,
) -> String {
    let file = rel(year, cli);
    let read = source_profile(entities, cli);
    let now = current_profile(entities, cli, waiting);
    let whose = match (&read, now) {
        (_, None) => Whose::Unknown,
        (SourceProfile::Refused(_), Some(_)) => Whose::InDoubt,
        (_, Some(now)) if read.name() == Some(now) => Whose::Read(now),
        (_, Some(now)) => Whose::NotRead(now),
    };
    let id = |profile: &str| {
        login_entity(entities, cli, profile).map_or("<id>".to_string(), |e| e.id.clone())
    };
    // The command for the login now called `profile`. A former name the waiting file
    // has goes with it, unless the history's has to.
    let command = |profile: &str, old: Option<&str>| {
        let old = old.or((waiting != profile).then_some(waiting));
        format!("`{}`", same_login_command(&id(profile), profile, old))
    };
    let recorded = match stored {
        History::Torn => {
            return format!(
                "{file} does not read. Repair it, and keep a copy first, since a pull that merges \
                 a check writes it anew; then see `tax doctor --only source-profiles`"
            )
        }
        History::Nothing => None,
        History::Held(h) => Some(capture_store::profile_of(h)),
        History::OtherLogin { recorded, .. } => Some(Some(recorded.as_str())),
    };
    let served = may_serve(year, today);
    let last_years = format!("the provider may no longer serve a {year} check");
    match (whose, recorded) {
        (Whose::InDoubt, _) => format!(
            "which login `{cli}` is read as is in doubt, so settle that first (`tax doctor --only \
             source-profiles`)"
        ),

        // Nothing stands in the way.
        (Whose::Read(now), None) if served => format!(
            "there is no {file} yet: the next pull that reads a {year} check merges them, and {} \
             does now",
            command(now, None)
        ),
        (Whose::Read(now), None) => {
            format!(
                "there is no {file}, and {last_years}: run {}",
                command(now, None)
            )
        }
        (Whose::Read(now), Some(Some(of))) if is_of(entities, cli, of, now) => match served {
            true => format!(
                "{file} is of this login: the next pull that reads a {year} check merges them, \
                 and {} does now",
                command(now, None)
            ),
            false => format!(
                "{file} is of this login, and {last_years}: run {}",
                command(now, None)
            ),
        },
        (Whose::Read(now), Some(None)) => format!(
            "{file} has no profile recorded, and the figures do not prove that it is profile \
             `{now}`'s. If it is the same login, run {}",
            command(now, None)
        ),
        (Whose::Read(now), Some(Some(of))) => match current_profile(entities, cli, of) {
            Some(theirs) => format!(
                "{file} is of profile `{of}`, the login of `{}`; it stays as it is and goes on \
                 counting. There is one history for each CLI and year, so these checks stay where \
                 they are and are not counted",
                id(theirs)
            ),
            None => format!(
                "{file} was read with profile `{of}`, which no entity names now. If it is the \
                 same login, run {}",
                command(now, Some(of))
            ),
        },

        (Whose::NotRead(now), recorded) => {
            let login = format!(
                "they are of `{}`'s login, which no pull reads any more",
                id(now)
            );
            match recorded {
                // A history of it would keep the login that is read now out.
                None if served => format!("{login}, and they stay where they are"),
                None => format!(
                    "{login}. There is no {file}: {} makes it",
                    command(now, None)
                ),
                Some(None) => format!(
                    "{login}. {file} has no profile recorded: if it is that login's, run {}",
                    command(now, None)
                ),
                Some(Some(of)) if is_of(entities, cli, of, now) => {
                    format!("{login}, and {file} is of it: run {}", command(now, None))
                }
                Some(Some(of)) => match current_profile(entities, cli, of) {
                    Some(theirs) => format!(
                        "{login}. {file} is of `{}`'s login, so it stays, and they stay where they \
                         are",
                        id(theirs)
                    ),
                    None => format!(
                        "{login}. {file} was read with profile `{of}`, which no entity names now: \
                         if it is that login's, run {}",
                        command(now, Some(of))
                    ),
                },
            }
        }

        (Whose::Unknown, recorded) => {
            let unknown = format!("no entity names profile `{waiting}` now, so no pull reads it");
            // A closed entity is not offered them for its CLI alone.
            let open = |now: &&str| {
                login_entity(entities, cli, now)
                    .is_some_and(|e| e.lifecycle() != EntityStatus::Closed)
            };
            let Some(now) = read.name().filter(open) else {
                return format!("{unknown}; they stay where they are");
            };
            let earlier = format!(
                "If it was an earlier name of `{}`'s login, run {}",
                id(now),
                command(now, None)
            );
            match recorded {
                None => format!("{unknown}. {earlier}"),
                Some(None) => format!(
                    "{unknown}. {earlier}; it takes {file}, which has no profile recorded, as that \
                     login's too"
                ),
                // The history itself is of the one login the command is for, or of
                // the same name nobody has: the command takes both.
                Some(Some(of)) if of == waiting || is_of(entities, cli, of, now) => {
                    format!("{unknown}; {file} stays as it is. {earlier}")
                }
                Some(Some(of)) => format!(
                    "{unknown}. {file} was read with profile `{of}`, another login or another \
                     earlier name, so it stays, and they stay where they are"
                ),
            }
        }
    }
}

/// Whether the provider can still answer with a check of `year`. It serves the newest
/// alone, which in January is the last one of the year before until the first payday.
fn may_serve(year: u16, today: &str) -> bool {
    let this_year = today.get(..4).and_then(|y| y.parse().ok()).unwrap_or(year);
    year >= this_year || (year + 1 == this_year && today.get(5..7) == Some("01"))
}

/// Whether `recorded` is a name the login now called `now` has or had.
fn is_of(entities: &[Entity], cli: &str, recorded: &str, now: &str) -> bool {
    login_names(entities, cli, now)
        .iter()
        .any(|n| n == recorded)
}

/// The waiting files of a login, by the profile each is kept under: the present
/// name's and every former one's.
pub type WaitingFiles = Vec<(String, Value)>;

/// [`read_waiting`] under every name in `names`.
pub fn waiting_of(
    store: &Store,
    year: u16,
    provider: &str,
    names: &[String],
) -> Result<WaitingFiles, CliError> {
    let mut out = Vec::new();
    for name in names {
        if let Some(held) = read_waiting(store, year, provider, name)? {
            out.push((name.clone(), held));
        }
    }
    Ok(out)
}

/// What a pull does with the stub it read.
#[derive(Debug, Default, PartialEq)]
pub struct Fold {
    /// The history to write, when it changes.
    pub history: Option<Value>,
    /// The present name's waiting file to write, when the stub joins no history.
    pub waiting: Option<Value>,
    /// The stub joined no history: none of its figures may be used.
    pub waits: bool,
    /// Every waiting stub is in the history ([`Self::history`], or the stored one
    /// when that does not change): empty the files.
    pub merged_waiting: bool,
    /// A history with no profile recorded was continued under this one.
    pub continued: bool,
}

/// Fold `stub`, read as the login `names` (its present profile first; empty with
/// none named), into what is stored ([`History::for_login`]). Its own history
/// takes it. One with no profile recorded, from before the registry named one,
/// takes it only when the figures prove one login ([`proves_one_login`]).
/// Otherwise the stub waits and the history stays as it is, byte for byte. One
/// that is no check of `year` belongs to neither, and changes nothing.
pub fn fold(
    stored: &History,
    waiting: &[(String, Value)],
    provider: &str,
    names: &[String],
    year: u16,
    as_of: &str,
    stub: &Value,
) -> Fold {
    if !is_of_year(stub, year) {
        return Fold::default();
    }
    let other = matches!(stored, History::OtherLogin { .. });
    let Some(profile) = names.first() else {
        // No profile is named, as before profiles. A history recorded under one is
        // refused before the read (`pull::held_by_others`).
        return Fold {
            history: (!other)
                .then(|| merge(stored.held(), provider, year, as_of, stub))
                .flatten(),
            waits: other,
            ..Fold::default()
        };
    };
    let unrecorded = stored
        .held()
        .is_some_and(|h| capture_store::profile_of(h).is_none());
    let proven =
        !other && (!unrecorded || stored.held().is_some_and(|h| proves_one_login(h, stub)));
    if !proven {
        let held = waiting.iter().find(|(name, _)| name == profile);
        let held = held.map(|(_, w)| w);
        return Fold {
            waiting: waiting_with(held, provider, profile, year, as_of, stub),
            waits: true,
            ..Fold::default()
        };
    }
    let with_stub = merge(stored.held(), provider, year, as_of, stub);
    let base = with_stub.as_ref().or(stored.held());
    // The check just read is the newer word on its date.
    let joined = base.and_then(|b| join_waiting(b, waiting, pay_date(stub), year, as_of));
    let merged_waiting = !waiting.is_empty() && base.is_some();
    let mut history = joined.or(with_stub);
    let renamed = stored
        .held()
        .is_some_and(|h| capture_store::profile_of(h).is_some_and(|recorded| recorded != profile));
    if history.is_none() && (unrecorded || renamed) {
        // Nothing new but the name it is recorded under.
        history = stored.held().cloned();
    }
    if let Some(h) = &mut history {
        h["profile"] = json!(profile);
    }
    Fold {
        continued: unrecorded && history.is_some(),
        history,
        waiting: None,
        waits: false,
        merged_waiting,
    }
}

/// `base` with every waiting stub merged but one dated `except`, or `None` when
/// none adds anything.
fn join_waiting(
    base: &Value,
    waiting: &[(String, Value)],
    except: Option<&str>,
    year: u16,
    as_of: &str,
) -> Option<Value> {
    let provider = base.get("provider").and_then(Value::as_str)?.to_string();
    let mut out: Option<Value> = None;
    for stub in waiting.iter().flat_map(|(_, w)| stubs(w)) {
        if pay_date(stub).is_some() && pay_date(stub) == except {
            continue;
        }
        if let Some(m) = merge(out.as_ref().or(Some(base)), &provider, year, as_of, stub) {
            out = Some(m);
        }
    }
    out
}

/// Whether `stub` and the history `held` are one person's at one employer, by
/// the figures alone: no stub names either. The same check is held already, with
/// its gross and its year-to-date gross equal; or the stub is dated after the
/// newest held one and its year-to-date gross is that one's plus this check's
/// gross, to the cent.
fn proves_one_login(held: &Value, stub: &Value) -> bool {
    let money = |v: &Value, path: &str| {
        let raw = v.pointer(path)?.as_str()?;
        crate::estimate::amount::Amount::parse(raw).ok()
    };
    let figures = |v: &Value| {
        Some((
            pay_date(v)?.to_string(),
            money(v, "/gross_pay/amount")?,
            money(v, "/ytd/gross_pay/amount")?,
        ))
    };
    let Some((date, gross, ytd)) = figures(stub) else {
        return false;
    };
    let list = stubs(held);
    if let Some(same) = list.iter().find(|s| pay_date(s) == Some(date.as_str())) {
        return figures(same) == Some((date, gross, ytd));
    }
    let newest = list
        .iter()
        .filter(|s| pay_date(s).is_some())
        .max_by(|a, b| pay_date(a).cmp(&pay_date(b)));
    match newest.and_then(|s| figures(s)) {
        Some((before, _, so_far)) => {
            date > before && ytd.cents().checked_sub(so_far.cents()) == Some(gross.cents())
        }
        None => false,
    }
}

/// What a history holds, as `tax entities update --same-login` reports it.
#[derive(Debug, Clone, Serialize)]
pub struct Joined {
    pub path: String,
    pub stubs: usize,
    pub first: String,
    pub last: String,
    /// How many of them had been waiting.
    pub waited: usize,
}

/// A year left as it is.
#[derive(Debug, Clone, Serialize)]
pub struct Skipped {
    pub year: u16,
    pub reason: SkipReason,
    pub path: String,
    pub why: String,
}

/// Why a year was left, for a script; each asks for something else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SkipReason {
    /// Its history is another login's: leave it.
    OtherLogin,
    /// Its history does not read: repair it.
    Unreadable,
    /// Its history records no profile: it counts as it is, and `--paystub-year`
    /// claims it.
    NoProfile,
}

/// What [`plan_join`] found to do.
#[derive(Default)]
pub struct JoinPlan {
    pub joined: Vec<Joined>,
    pub skipped: Vec<Skipped>,
    /// The histories to write, for the collector, which writes them.
    pub writes: Vec<JoinWrite>,
}

/// One year's merged history and the waiting files it empties.
pub struct JoinWrite {
    pub year: u16,
    pub history: Value,
    pub waiting: Vec<String>,
}

/// The person said that `names` are one login's at `provider` (its present profile
/// first): what [`JoinPlan::write`] will record, year by year. A year is joined when
/// checks of the login wait for it or its history records one of the names, and the
/// year `claimed` when its history records no profile. Every other year is left as it
/// is and reported: an unrecorded history says nothing of whose it is, and once it is
/// recorded as one login's, no command takes that back. Everything that cannot be
/// done is an error here, before anything is written.
pub fn plan_join(
    store: &Store,
    entities: &[Entity],
    provider: &str,
    names: &[String],
    claimed: Option<u16>,
    as_of: &str,
) -> Result<JoinPlan, CliError> {
    let Some(profile) = names.first() else {
        return Ok(JoinPlan::default());
    };
    let mut years: Vec<u16> = all_waiting(store)?
        .into_iter()
        .filter(|w| w.provider == provider && names.contains(&w.profile))
        .map(|w| w.year)
        .collect();
    for rel in store.backend().list_files_recursive(DIR)? {
        if let Some((year, name)) = rel.split_once('/') {
            if name == format!("{provider}.json") {
                years.extend(year.parse::<u16>());
            }
        }
    }
    years.sort_unstable();
    years.dedup();
    if let Some(year) = claimed.filter(|y| !years.contains(y)) {
        return Err(CliError::Usage(format!(
            "--paystub-year {year}: there is no {} and no check waits for it",
            rel(year, provider)
        )));
    }
    let mut plan = JoinPlan::default();
    for year in years {
        let waiting = waiting_of(store, year, provider, names)?;
        // By name, past the registry: it does not say yet what this command will.
        let path = rel(year, provider);
        let held = match store.backend().read_file(&path)? {
            None => History::Nothing,
            Some(text) => match serde_json::from_str::<Value>(&text) {
                Ok(v) if v.get("schema").and_then(Value::as_str) == Some(PAYSTUBS_SCHEMA) => {
                    History::Held(v).for_login(entities, names, year, provider)
                }
                _ => History::Torn,
            },
        };
        let held = match held {
            History::Held(h) => Some(h),
            History::Nothing => None,
            // With nothing to merge into it, it is not this command's to judge.
            History::Torn if waiting.is_empty() && claimed != Some(year) => {
                let why = format!("{path} does not read; repair it");
                plan.skipped.push(Skipped {
                    year,
                    reason: SkipReason::Unreadable,
                    path,
                    why,
                });
                continue;
            }
            History::Torn => {
                return Err(CliError::Other(format!(
                    "{} does not read, so no paystub can be merged into it; nothing was changed",
                    store.backend().display_path(&path)
                )))
            }
            History::OtherLogin { recorded, .. } => {
                let why = whose_year(entities, provider, &path, &recorded, profile);
                plan.skipped.push(Skipped {
                    year,
                    reason: SkipReason::OtherLogin,
                    path,
                    why,
                });
                continue;
            }
        };
        let recorded = held.as_ref().and_then(capture_store::profile_of);
        if held.is_some() && recorded == Some(profile) && waiting.is_empty() {
            continue;
        }
        if held.is_some() && recorded.is_none() && waiting.is_empty() && claimed != Some(year) {
            let why = format!(
                "{path} records no profile and goes on counting as it does; there is nothing to \
                 mend. A pull that reads a {year} check continues it when the figures prove it is \
                 one login's. To claim it for this login, add `--paystub-year {year}`"
            );
            plan.skipped.push(Skipped {
                year,
                reason: SkipReason::NoProfile,
                path,
                why,
            });
            continue;
        }
        let empty = json!({
            "schema": PAYSTUBS_SCHEMA, "provider": provider, "year": year, "as_of": as_of,
            "stubs": [],
        });
        let base = held.as_ref().unwrap_or(&empty);
        let mut merged =
            join_waiting(base, &waiting, None, year, as_of).unwrap_or_else(|| base.clone());
        merged["profile"] = json!(profile);
        let mut report = span(year, provider, &merged);
        report.waited = waiting.iter().map(|(_, w)| stubs(w).len()).sum();
        plan.joined.push(report);
        plan.writes.push(JoinWrite {
            year,
            history: merged,
            waiting: waiting.into_iter().map(|(name, _)| name).collect(),
        });
    }
    Ok(plan)
}

/// Why a join leaves the year of `path`, whose history records `recorded`. A linked
/// entity's is good and stays; only a name no entity has may be an old one of this
/// login, now called `profile`.
fn whose_year(entities: &[Entity], cli: &str, path: &str, recorded: &str, profile: &str) -> String {
    let id = |profile: &str| {
        login_entity(entities, cli, profile).map_or("<id>".to_string(), |e| e.id.clone())
    };
    match current_profile(entities, cli, recorded) {
        Some(theirs) => format!(
            "{path} is of profile `{recorded}`, the login of `{}`; it stays as it is and goes on \
             counting",
            id(theirs)
        ),
        None => format!(
            "{path} was read with profile `{recorded}`, which no entity names now, so it does not \
             count. If that is an earlier name of this login, run `{}`",
            same_login_command(&id(profile), profile, Some(recorded))
        ),
    }
}

pub fn span(year: u16, provider: &str, history: &Value) -> Joined {
    let dates: Vec<&str> = stubs(history).into_iter().filter_map(pay_date).collect();
    Joined {
        path: rel(year, provider),
        stubs: dates.len(),
        first: dates.first().unwrap_or(&"").to_string(),
        last: dates.last().unwrap_or(&"").to_string(),
        waited: 0,
    }
}

/// A waiting file with no stub in it.
pub fn no_waiting(year: u16, provider: &str, profile: &str) -> Value {
    json!({
        "schema": WAITING_SCHEMA, "provider": provider, "profile": profile, "year": year,
        "stubs": [],
    })
}

/// Every provider's stored history for the year: `(readable, torn)`, the
/// torn files named by provider.
pub fn read_year(store: &Store, year: u16) -> Result<(Vec<Value>, Vec<Unread>), CliError> {
    capture_store::read_year_split(store, DIR, year, PAYSTUBS_SCHEMA)
}

/// A stub's pay date, when it carries a well-formed one.
fn pay_date(stub: &Value) -> Option<&str> {
    stub.get("pay_date")
        .and_then(Value::as_str)
        .filter(|d| crate::core::time::iso_days(d).is_some())
}

/// The stubs of an envelope, oldest pay date first.
pub fn stubs(envelope: &Value) -> Vec<&Value> {
    envelope
        .get("stubs")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default()
}

/// The pay dates an envelope's stubs carry, oldest first — what settles a
/// semimonthly pay cycle one stub leaves ambiguous.
pub fn pay_dates(envelope: &Value) -> Vec<crate::dates::Civil> {
    stubs(envelope)
        .into_iter()
        .filter_map(pay_date)
        .filter_map(|d| crate::dates::parse_iso(d).ok())
        .collect()
}

fn is_of_year(stub: &Value, year: u16) -> bool {
    pay_date(stub).is_some_and(|date| date.starts_with(&format!("{year}-")))
}

/// Merge `stub` into the stored history: a new pay date is added, a pay
/// date already held is replaced by the newer read. `None` when nothing
/// would change (the same stub again, a stub from another year, or one
/// with no pay date), so a re-pull that learned nothing writes nothing.
pub fn merge(
    stored: Option<&Value>,
    provider: &str,
    year: u16,
    as_of: &str,
    stub: &Value,
) -> Option<Value> {
    let date = pay_date(stub).filter(|_| is_of_year(stub, year))?;
    let mut list: Vec<Value> = stored
        .map(stubs)
        .unwrap_or_default()
        .into_iter()
        .filter(|s| pay_date(s).is_some())
        .cloned()
        .collect();
    match list.iter_mut().find(|s| pay_date(s) == Some(date)) {
        Some(held) if held == stub => return None,
        Some(held) => *held = stub.clone(),
        None => list.push(stub.clone()),
    }
    list.sort_by(|a, b| pay_date(a).cmp(&pay_date(b)));
    Some(json!({
        "schema": PAYSTUBS_SCHEMA,
        "provider": provider,
        "year": year,
        "as_of": as_of,
        "stubs": list,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn employer(id: &str, status: &str, profile: &str, former: &[&str]) -> Entity {
        serde_json::from_value(json!({
            "id": id, "name": id, "kind": "employer", "status": status, "source_cli": "insp",
            "source_profile": profile, "former_source_profiles": former,
        }))
        .unwrap()
    }

    /// Every row of the advice: whose login the waiting file is, the year's history,
    /// and whether the provider can still serve a check of that year.
    #[test]
    fn the_advice_on_waiting_checks_row_by_row() {
        // `job` is read now; `old-job` is closed, with a login of its own.
        let entities = [
            employer("job", "active", "work", &["work0"]),
            employer("old-job", "closed", "old", &["old0"]),
        ];
        let held = |profile: Option<&str>| {
            let mut h = recorded("", &[check("2026-01-15", "100.00")]);
            match profile {
                Some(p) => h["profile"] = json!(p),
                None => drop(h.as_object_mut().unwrap().remove("profile")),
            }
            History::Held(h)
        };
        // What `read_to_merge` answers for a name no entity has.
        let other = |p: &str| History::OtherLogin {
            recorded: p.into(),
            why: String::new(),
        };
        let job = "`tax entities update job --source-profile work --same-login`";
        let job_old = "`tax entities update job --source-profile work --same-login=work0`";
        let job_gone = "`tax entities update job --source-profile work --same-login=gone`";
        let job_lost = "`tax entities update job --source-profile work --same-login=lost`";
        let old = "`tax entities update old-job --source-profile old --same-login`";
        let old_gone = "`tax entities update old-job --source-profile old --same-login=gone`";
        let (next, none) = ("the next pull that reads a 2026 check merges them", "");
        let (late, theirs) = (
            "may no longer serve a 2026 check",
            "the login of `old-job`; it stays",
        );
        let stays = "they stay where they are";
        let unread = "`old-job`'s login, which no pull reads any more";
        let lost = "no entity names profile `lost` now, so no pull reads it";
        // (waiting, history, [says, command] while the year runs, the same after it).
        // An empty command: none is given.
        type Row<'a> = (&'a str, History, [&'a str; 2], [&'a str; 2]);
        let rows: Vec<Row> = vec![
            // The login pulls read now.
            ("work", History::Nothing, [next, job], [late, job]),
            (
                "work",
                held(None),
                ["do not prove", job],
                ["do not prove", job],
            ),
            ("work", held(Some("work")), [next, job], [late, job]),
            ("work", held(Some("work0")), [next, job], [late, job]),
            ("work", held(Some("old")), [theirs, none], [theirs, none]),
            ("work", other("old"), [theirs, none], [theirs, none]),
            (
                "work",
                other("gone"),
                ["`gone`", job_gone],
                ["`gone`", job_gone],
            ),
            // A former name of it.
            ("work0", History::Nothing, [next, job_old], [late, job_old]),
            (
                "work0",
                held(None),
                ["do not prove", job_old],
                ["do not prove", job_old],
            ),
            (
                "work0",
                held(Some("work")),
                [next, job_old],
                [late, job_old],
            ),
            ("work0", held(Some("old")), [theirs, none], [theirs, none]),
            (
                "work0",
                other("gone"),
                ["`gone`", job_gone],
                ["`gone`", job_gone],
            ),
            // A closed entity's.
            ("old", History::Nothing, [stays, none], [unread, old]),
            ("old", held(None), [unread, old], [unread, old]),
            ("old", held(Some("old0")), [unread, old], [unread, old]),
            ("old", held(Some("work")), [stays, none], [stays, none]),
            ("old", other("work0"), [stays, none], [stays, none]),
            ("old", other("gone"), [unread, old_gone], [unread, old_gone]),
            // A name no entity has.
            ("lost", History::Nothing, [lost, job_lost], [lost, job_lost]),
            ("lost", held(None), [lost, job_lost], [lost, job_lost]),
            (
                "lost",
                held(Some("work")),
                ["insp.json stays", job_lost],
                [lost, job_lost],
            ),
            ("lost", other("lost"), [lost, job_lost], [lost, job_lost]),
            ("lost", held(Some("old")), [stays, none], [stays, none]),
            ("lost", other("gone"), [stays, none], [stays, none]),
        ];
        for (waiting, stored, running, over) in &rows {
            for (today, [says, command]) in [
                ("2026-09-15", running),
                // The last check of the year is the newest until the first payday.
                ("2027-01-05", running),
                ("2027-02-01", over),
            ] {
                let said = why_it_waits(&entities, "insp", waiting, stored, 2026, today);
                let what = format!("{waiting}, {stored:?}, in {today}: {said}");
                assert!(said.contains(says), "{what}");
                match command.is_empty() {
                    true => assert!(!said.contains("tax entities update"), "{what}"),
                    false => assert!(said.contains(command), "{what}"),
                }
                assert!(!said.to_lowercase().contains("move"), "{what}");
                // Nothing promises a pull that cannot come.
                assert!(
                    today < "2027-02" || !said.contains("the next pull"),
                    "{what}"
                );
                assert!(!said.contains("--source-profile lost"), "{what}");
            }
        }
        // A file that does not read comes first, for every login.
        for waiting in ["work", "work0", "old", "lost"] {
            for today in ["2026-09-15", "2027-02-01"] {
                let said = why_it_waits(&entities, "insp", waiting, &History::Torn, 2026, today);
                assert!(
                    said.contains("Repair it")
                        && !said.to_lowercase().contains("move")
                        && !said.contains("tax entities update"),
                    "{said}"
                );
            }
        }
        // The name nobody has, with only a closed entity on the CLI.
        let said = why_it_waits(
            &entities[1..],
            "insp",
            "lost",
            &History::Nothing,
            2026,
            "2026-09-15",
        );
        assert!(said.contains(stays) && !said.contains("update"), "{said}");
        // Two open logins: which one is read is settled first. None: nothing to join.
        let doubt = [
            entities[0].clone(),
            employer("second", "active", "other", &[]),
        ];
        let said = why_it_waits(
            &doubt,
            "insp",
            "work",
            &History::Nothing,
            2026,
            "2026-09-15",
        );
        assert!(
            said.contains("in doubt") && !said.contains("update"),
            "{said}"
        );
        let said = why_it_waits(&[], "insp", "work", &History::Nothing, 2026, "2026-09-15");
        assert!(said.contains(stays) && !said.contains("update"), "{said}");
    }

    fn check(date: &str, ytd: &str) -> Value {
        json!({ "pay_date": date, "gross_pay": { "amount": "100.00" },
                "ytd": { "gross_pay": { "amount": ytd } } })
    }

    fn recorded(profile: &str, checks: &[Value]) -> Value {
        json!({ "schema": PAYSTUBS_SCHEMA, "provider": "insp", "year": 2026,
                "as_of": "2026-01-01", "stubs": checks, "profile": profile })
    }

    /// The check just read is the newer word on its date, and what waits is merged
    /// beside it, also from under a former name.
    #[test]
    fn a_waiting_copy_never_replaces_the_check_just_read() {
        let names = ["work".to_string(), "old".to_string()];
        let stored = History::Held(recorded("old", &[check("2026-01-15", "100.00")]));
        let waiting = vec![(
            "old".to_string(),
            recorded(
                "old",
                &[check("2026-01-29", "1.00"), check("2026-02-12", "300.00")],
            ),
        )];
        let fresh = check("2026-01-29", "200.00");
        let done = fold(
            &stored,
            &waiting,
            "insp",
            &names,
            2026,
            "2026-03-01",
            &fresh,
        );
        let history = done.history.unwrap();
        assert!(done.merged_waiting && !done.waits && !done.continued);
        assert_eq!(history["profile"], "work");
        assert_eq!(history["stubs"][1], fresh);
        assert_eq!(history["stubs"].as_array().unwrap().len(), 3);
    }

    /// Every waiting check is held already: nothing to write but the empty files.
    #[test]
    fn waiting_checks_that_are_held_already_are_merged() {
        let names = ["work".to_string()];
        let checks = [check("2026-01-15", "100.00"), check("2026-01-29", "200.00")];
        let stored = History::Held(recorded("work", &checks));
        let waiting = vec![("work".to_string(), recorded("work", &checks))];
        let done = fold(
            &stored,
            &waiting,
            "insp",
            &names,
            2026,
            "2026-03-01",
            &checks[1],
        );
        assert!(done.merged_waiting && !done.waits);
        assert_eq!((done.history, done.waiting), (None, None));
    }

    fn stub(date: &str, ytd: &str) -> Value {
        json!({
            "schema": "paycheck/v1",
            "pay_date": date,
            "ytd": { "gross_pay": { "amount": ytd, "currency": "USD" } },
        })
    }

    #[test]
    fn merge_adds_new_pay_dates_in_order_and_replaces_a_reread() {
        let first = merge(
            None,
            "insp",
            2026,
            "2026-03-01",
            &stub("2026-02-27", "100.00"),
        )
        .unwrap();
        assert_eq!(first["schema"], PAYSTUBS_SCHEMA);
        let second = merge(
            Some(&first),
            "insp",
            2026,
            "2026-02-01",
            &stub("2026-01-30", "50.00"),
        )
        .unwrap();
        let dates: Vec<&str> = stubs(&second)
            .iter()
            .map(|s| s["pay_date"].as_str().unwrap())
            .collect();
        assert_eq!(dates, ["2026-01-30", "2026-02-27"]);
        // The same stub again changes nothing.
        assert!(merge(
            Some(&second),
            "insp",
            2026,
            "2026-03-02",
            &stub("2026-02-27", "100.00")
        )
        .is_none());
        // A corrected re-read of a held pay date replaces it.
        let fixed = merge(
            Some(&second),
            "insp",
            2026,
            "2026-03-02",
            &stub("2026-02-27", "101.00"),
        )
        .unwrap();
        assert_eq!(stubs(&fixed).len(), 2);
        assert_eq!(stubs(&fixed)[1]["ytd"]["gross_pay"]["amount"], "101.00");
    }

    #[test]
    fn merge_ignores_a_stub_from_another_year_or_without_a_date() {
        assert!(merge(
            None,
            "insp",
            2026,
            "2026-01-05",
            &stub("2025-12-31", "9.00")
        )
        .is_none());
        assert!(merge(
            None,
            "insp",
            2026,
            "2026-01-05",
            &json!({ "schema": "paycheck/v1" })
        )
        .is_none());
        assert!(merge(
            None,
            "insp",
            2026,
            "2026-01-05",
            &stub("2026-02-30", "9.00")
        )
        .is_none());
    }
}
