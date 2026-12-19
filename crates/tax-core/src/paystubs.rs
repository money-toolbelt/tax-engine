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
    /// The file does not read, or is under another schema or another version of
    /// this one: never merged into, never written over. A check read beside it
    /// waits until the file is repaired, under the profile it was read with;
    /// with none named it is kept nowhere ([`Fold::not_kept`]).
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
/// machine read. By name the read finds that history. The collector, which
/// writes, must still confirm the file is unchanged, or still absent, when it
/// writes the merge: nothing here can.
///
/// A file at the path that is no history of this schema (none, or an unrelated
/// one) is [`History::Torn`], not [`History::Nothing`]: the merge would
/// otherwise write over it.
pub fn read_to_merge(store: &Store, year: u16, provider: &str) -> Result<History, CliError> {
    let path = rel(year, provider);
    let (readable, unread) = capture_store::read_one_split(store, &path, PAYSTUBS_SCHEMA)?;
    match held_by(&readable, &unread, provider) {
        History::Nothing if store.backend().read_file(&path)?.is_some() => Ok(History::Torn),
        history => Ok(history),
    }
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
    /// Why the file does not parse ([`read_waiting`]), when it does not. Its
    /// stubs are then not counted, and only a read of this login's own files
    /// fails on it. Its name still says a check of this login waited that year.
    pub unreadable: Option<String>,
}

/// Every file of waiting stubs, for `tax doctor`. One that does not parse is
/// listed with why, so one provider's bad file does not stop the listing. A
/// data root that does not answer is an error ([`crate::drive::is_failed_read`]).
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
        match read_waiting(store, year, &provider, &profile) {
            Err(e) if crate::drive::is_failed_read(&e) => return Err(e),
            Ok(Some(held)) => out.push(Waiting {
                year,
                provider,
                profile,
                stubs: stubs(&held).len(),
                unreadable: None,
            }),
            Ok(None) => {}
            Err(e) => out.push(Waiting {
                year,
                provider,
                profile,
                stubs: 0,
                unreadable: Some(e.to_string()),
            }),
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
                "{file} does not read, so no check is merged into it and none is written over \
                 it. Repair it; then see `tax doctor --only source-profiles`"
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
    /// The stub joined no history and no waiting file can keep it: no profile
    /// is named, so there is no login to keep it under, and the stored history
    /// does not read or is another login's. The collector reports the check as
    /// not saved.
    pub not_kept: bool,
}

/// Fold `stub`, read as the login `names` (its present profile first; empty with
/// none named), into what is stored ([`History::for_login`]). Its own history
/// takes it. One with no profile recorded, from before the registry named one,
/// takes it only when the figures prove one login ([`proves_one_login`]).
/// Otherwise the stub waits and the history stays as it is, byte for byte. A
/// history that does not read ([`History::Torn`]) takes nothing either: the
/// stub waits beside it under the present profile, or, with none named, is
/// kept nowhere ([`Fold::not_kept`]). One that is no check of `year` belongs to
/// neither, and changes nothing.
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
    let torn = matches!(stored, History::Torn);
    let Some(profile) = names.first() else {
        // No profile is named, as before profiles. The collector refuses a
        // history recorded under one before the read; if one gets here anyway,
        // the stub is kept nowhere and `not_kept` says so.
        return Fold {
            history: (!other && !torn)
                .then(|| merge(stored.held(), provider, year, as_of, stub))
                .flatten(),
            waits: other || torn,
            not_kept: other || torn,
            ..Fold::default()
        };
    };
    let unrecorded = stored
        .held()
        .is_some_and(|h| capture_store::profile_of(h).is_none());
    let proven = !other
        && !torn
        && (!unrecorded || stored.held().is_some_and(|h| proves_one_login(h, stub)));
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
        not_kept: false,
    }
}

/// `base` with every waiting stub merged but one dated `except`, or `None` when
/// none adds anything. `waiting` is in [`waiting_of`]'s order, the present
/// name's file first; it is applied last, so of two waiting copies of one pay
/// date the present name's, the newer read, is the one kept.
fn join_waiting(
    base: &Value,
    waiting: &[(String, Value)],
    except: Option<&str>,
    year: u16,
    as_of: &str,
) -> Option<Value> {
    let provider = base.get("provider").and_then(Value::as_str)?.to_string();
    let mut out: Option<Value> = None;
    for stub in waiting.iter().rev().flat_map(|(_, w)| stubs(w)) {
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
mod tests;
