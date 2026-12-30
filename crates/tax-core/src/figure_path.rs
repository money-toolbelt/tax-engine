//! The figure-path grammar and the one predicate that says which paths are
//! figures — a leaf module with no knowledge of scenario values or trails,
//! so both the schema layer (`estimate::scenario` validates ledger keys and
//! decision links with it) and the command layer (`provenance`) can depend
//! on it without depending on each other.
//!
//! A figure is addressed by a **dotted key path** into the scenario JSON —
//! `wages`, `itemized.charitable`, `withholding_plan.per_check_extra`,
//! `schedule_e.0.depreciation`, `filing_split.spouse_a.wages`. A segment
//! that is a bare integer indexes an array. This is the spelling `pulled`
//! already uses for its nested stamps (`withholding_plan.remaining_checks`),
//! so the two provenance maps share one key vocabulary; the JSON-pointer
//! form is mechanical ([`pointer`]).

/// Dotted paths that are not figures even when numeric: the envelope, the
/// provenance and decisions ledgers, and the schema's non-money numeric
/// leaves. Each entry excludes itself AND its whole subtree (`sources`
/// covers `sources.wages.value`), so the writer and the readers agree on
/// every path a ledger entry could name.
pub const NON_FIGURE_PATHS: [&str; 11] = [
    "schema",
    "tax_year",
    "filing_status",
    "note",
    "pulled",
    "sources",
    "decisions",
    // A yield (`Rate`), not money — `estimate::scenario::Savings`.
    "savings.hysa_apy",
    // A months-of-cover preference (`u8`), not money.
    "savings.emergency_months_target",
    // Account designations (provider, account, role), not money — an
    // account number or type can look numeric.
    "savings.accounts",
    // The IRA account designations (provider, account, owner), likewise.
    "ira.accounts",
];

/// Is this path one a figure can live at? The ONE predicate behind both
/// sides of the ledger: the readers (`provenance::figures`, and so `--why`
/// and the doctor) skip everything else; the writers (`tax note figure`,
/// a decision's `figures` links) refuse it — a ledger entry no reader could
/// surface must never be written. Syntax is [`segments`]' job; this is
/// meaning only.
pub fn is_figure_path(path: &str) -> bool {
    !NON_FIGURE_PATHS
        .iter()
        .any(|p| path == *p || path.starts_with(&format!("{p}.")))
        && business_figure(path)
}

/// The money leaves of a business (`estimate::business`): its income and
/// each cost's amount. Everything else in a business is a fact — a date, a
/// category, a business-use percent, a free-text name — some of which can
/// read as a number (`"62.5"`, a description `"2026"`), so the business
/// block lists its figures rather than its exclusions.
const BUSINESS_FIGURES: [&str; 4] = [
    "gross_receipts",
    "returns_allowances",
    "other_income",
    "amount",
];

/// Is this path, under `businesses`, a container or one of its figures?
/// Any path outside `businesses` passes.
fn business_figure(path: &str) -> bool {
    if path != "businesses" && !path.starts_with("businesses.") {
        return true;
    }
    let parts: Vec<&str> = path.split('.').collect();
    let last = parts[parts.len() - 1];
    let index = |seg: &str| seg.chars().all(|c| c.is_ascii_digit());
    let container = parts.len() == 1
        || (parts.len() == 2 && index(last))
        || (parts.len() == 3 && last == "costs")
        || (parts.len() == 4 && parts[2] == "costs" && index(last));
    let figure = match parts.len() {
        3 => BUSINESS_FIGURES[..3].contains(&last),
        5 => parts[2] == "costs" && last == "amount",
        _ => false,
    };
    container || figure
}

/// One segment of a figure path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    Key(String),
    Index(usize),
}

/// Parse a dotted figure path. Segments are non-empty; a key is `[a-z0-9_]`
/// (the scenario's own key alphabet — `deny_unknown_fields` guarantees no
/// key needs escaping); a bare integer is an array index.
pub fn segments(path: &str) -> Result<Vec<Segment>, String> {
    if path.is_empty() {
        return Err("figure path is empty".into());
    }
    path.split('.')
        .map(|seg| {
            if seg.is_empty() {
                return Err(format!("figure path `{path}` has an empty segment"));
            }
            if seg.chars().all(|c| c.is_ascii_digit()) {
                return seg
                    .parse::<usize>()
                    .map(Segment::Index)
                    .map_err(|_| format!("figure path `{path}`: index `{seg}` is too large"));
            }
            if !seg
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            {
                return Err(format!(
                    "figure path `{path}`: segment `{seg}` is not a scenario key \
                     (lowercase letters, digits and `_`; a bare integer indexes an array)"
                ));
            }
            Ok(Segment::Key(seg.to_string()))
        })
        .collect()
}

/// The JSON-pointer spelling of a figure path (`schedule_e.0.depreciation`
/// → `/schedule_e/0/depreciation`).
pub fn pointer(path: &str) -> Result<String, String> {
    let segs = segments(path)?;
    Ok(segs.iter().fold(String::new(), |mut acc, s| {
        acc.push('/');
        match s {
            Segment::Key(k) => acc.push_str(k),
            Segment::Index(i) => acc.push_str(&i.to_string()),
        }
        acc
    }))
}
