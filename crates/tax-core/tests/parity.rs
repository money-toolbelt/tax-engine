//! Parity with the predecessor CLI: each invented household under
//! `tests/fixtures/households/<name>/` holds a data root (`root/`), the
//! year and date it is computed for (`case.json`), and what the predecessor
//! printed for it (`expected/<mode>.json`, written by
//! `scripts/regenerate-expected.sh`). tax-core must print the same JSON,
//! key order included.

use std::path::{Path, PathBuf};

use serde_json::Value;
use tax_core::drive::{Backend, MemoryRoot};
use tax_core::store::Store;

/// The households and the modes each runs. A household added, dropped or
/// lost in a merge is a deliberate edit here, never silently less parity.
const HOUSEHOLDS: &[(&str, &[&str])] = &[
    ("capital-gains-trades", &["estimate"]),
    ("corporate-actions", &["estimate"]),
    ("filing-split", &["estimate", "split"]),
    ("itemized-salt", &["estimate"]),
    ("schedule-e-rental", &["estimate"]),
    ("state-part-year", &["estimate"]),
    ("wages-withholding", &["estimate"]),
];

fn households() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/households")
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            walk(root, &path, out);
        } else {
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, std::fs::read_to_string(&path).unwrap()));
        }
    }
}

fn store_of(root: &Path) -> Store {
    let mut files = Vec::new();
    walk(root, root, &mut files);
    Store::new(Backend::new(MemoryRoot::new(files)))
}

/// The fields tax-engine adds to `tax-estimate/v1` that the predecessor
/// never printed (the README lists them), as `(block, key)`: the block a
/// `/`-separated path from the top level, which an empty block is.
const ADDED: [(&str, &str); 11] = [
    ("realized", "by_month"),
    ("realized", "breakdown"),
    ("income", "wages_by_source"),
    ("income", "social_security_wages"),
    ("income", "schedule_c_net"),
    ("", "business"),
    ("", "form_4562"),
    ("", "schedule_se"),
    ("", "qbi"),
    ("adjustments", "self_employment_tax"),
    ("realized/wash_sales", "same_purchase"),
];

/// Wording tax-engine changed in the predecessor's messages, as
/// `(predecessor, tax-engine)`: the README lists these too. The predecessor's
/// text in the expected output is replaced before the comparison, so the
/// expected files stay what the predecessor printed.
const WORDING: [(&str, &str); 2] = [
    (
        "a part-year Massachusetts household can add",
        "a part-year Massachusetts resident can add",
    ),
    ("household wages exceed", "the return's wages exceed"),
];

/// The predecessor's output with [`WORDING`] applied.
fn reworded(want: String) -> String {
    WORDING
        .iter()
        .fold(want, |text, (old, new)| text.replace(old, new))
}

/// The fields tax-engine adds to each entry of an array the predecessor
/// printed, as `(array, key)`: the array a `/`-separated path from the top
/// level.
const ADDED_IN_EACH: [(&str, &str); 1] = [("realized/history", "missing_stale")];

/// `estimate` with the added fields taken out, for the comparison with the
/// predecessor's output.
fn without_additions(mut estimate: Value) -> Value {
    for (array, key) in ADDED_IN_EACH {
        if let Some(entries) = estimate
            .pointer_mut(&format!("/{array}"))
            .and_then(Value::as_array_mut)
        {
            for entry in entries.iter_mut().filter_map(Value::as_object_mut) {
                entry.shift_remove(key);
            }
        }
    }
    for (block, key) in ADDED {
        let b = if block.is_empty() {
            estimate.as_object_mut()
        } else {
            estimate
                .pointer_mut(&format!("/{block}"))
                .and_then(Value::as_object_mut)
        };
        if let Some(b) = b {
            b.shift_remove(key);
        }
    }
    estimate
}

/// Every household's every mode, compared as pretty-printed JSON so a
/// difference in key order fails too. Returns the failures.
fn run_all() -> Vec<String> {
    let mut failures = Vec::new();
    let mut names: Vec<PathBuf> = std::fs::read_dir(households())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    names.sort();
    let listed: Vec<String> = names
        .iter()
        .map(|d| d.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    let pinned: Vec<&str> = HOUSEHOLDS.iter().map(|(n, _)| *n).collect();
    assert_eq!(
        listed,
        pinned,
        "the households under {}",
        households().display()
    );
    for dir in names {
        let name = dir.file_name().unwrap().to_string_lossy().to_string();
        let case: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("case.json")).unwrap()).unwrap();
        // The modes are the pinned ones, and each has its expected output
        // and no expected output is left without a mode.
        let mut modes: Vec<&str> = case["modes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m.as_str().unwrap())
            .collect();
        modes.sort();
        let mut pinned_modes = HOUSEHOLDS
            .iter()
            .find(|(n, _)| *n == name)
            .unwrap()
            .1
            .to_vec();
        pinned_modes.sort();
        assert_eq!(modes, pinned_modes, "{name}: case.json's modes");
        let mut stems: Vec<String> = std::fs::read_dir(dir.join("expected"))
            .unwrap()
            .map(|e| {
                e.unwrap()
                    .path()
                    .file_stem()
                    .unwrap()
                    .to_string_lossy()
                    .to_string()
            })
            .collect();
        stems.sort();
        assert_eq!(stems, modes, "{name}: the files under expected/");
        let year = case["tax_year"].as_u64().unwrap() as u16;
        let as_of = case["as_of"].as_str().unwrap();
        let store = store_of(&dir.join("root"));
        for mode in case["modes"].as_array().unwrap() {
            let mode = mode.as_str().unwrap();
            let got = match mode {
                "estimate" => tax_core::commands::estimate::estimate(&store, year, as_of),
                "split" => tax_core::commands::estimate::split(&store, year, as_of),
                other => panic!("{name}: unknown mode {other}"),
            }
            .unwrap_or_else(|e| panic!("{name} {mode}: {e}"));
            let got = without_additions(got);
            let path = dir.join("expected").join(format!("{mode}.json"));
            let want: Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let (got, want) = (
                serde_json::to_string_pretty(&got).unwrap(),
                reworded(serde_json::to_string_pretty(&want).unwrap()),
            );
            if got != want {
                let line = got
                    .lines()
                    .zip(want.lines())
                    .position(|(a, b)| a != b)
                    .unwrap_or(got.lines().count().min(want.lines().count()));
                failures.push(format!(
                    "{name} {mode}: differs from {} at line {}:\n  got:  {}\n  want: {}",
                    path.display(),
                    line + 1,
                    got.lines().nth(line).unwrap_or("<end>"),
                    want.lines().nth(line).unwrap_or("<end>"),
                ));
            }
        }
    }
    failures
}

#[test]
fn every_household_matches_the_predecessor() {
    let failures = run_all();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A Money object's or a decimal string's cents.
fn cents(v: &Value) -> i64 {
    let s = v
        .get("amount")
        .unwrap_or(v)
        .as_str()
        .unwrap_or_else(|| panic!("not an amount: {v}"));
    let (whole, frac) = s.split_once('.').unwrap_or((s, "00"));
    let sign = if whole.starts_with('-') { -1 } else { 1 };
    let whole: i64 = whole.trim_start_matches('-').parse().unwrap();
    sign * (whole * 100 + frac.parse::<i64>().unwrap())
}

/// On every household with trades, the added fields add up to the
/// realized figure: the months and the books to its short-term and
/// long-term gain, the months' disallowed loss to the books'.
#[test]
fn the_added_realized_fields_add_up_to_the_figure() {
    let mut checked = 0;
    for entry in std::fs::read_dir(households()).unwrap() {
        let dir = entry.unwrap().path();
        if !dir.is_dir() {
            continue;
        }
        let case: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("case.json")).unwrap()).unwrap();
        let year = case["tax_year"].as_u64().unwrap() as u16;
        let as_of = case["as_of"].as_str().unwrap();
        let got = tax_core::commands::estimate::estimate(&store_of(&dir.join("root")), year, as_of)
            .unwrap();
        let Some(r) = got.get("realized") else {
            continue;
        };
        let name = dir.display();
        let months = r["by_month"].as_array().unwrap();
        assert_eq!(months.len(), 12, "{name}");
        let sum = |key: &str| months.iter().map(|m| cents(&m[key])).sum::<i64>();
        assert_eq!(sum("short_term"), cents(&r["short_term"]), "{name}");
        assert_eq!(sum("long_term"), cents(&r["long_term"]), "{name}");
        let books = r["breakdown"].as_array().unwrap();
        let part = |b: &Value, term: &str| {
            cents(&b[term]["gain"])
                + b["section_1256"]
                    .get(format!("{term}_gain"))
                    .map_or(0, cents)
        };
        let short: i64 = books.iter().map(|b| part(b, "short_term")).sum();
        let long: i64 = books.iter().map(|b| part(b, "long_term")).sum();
        assert_eq!(short, cents(&r["short_term"]), "{name}");
        assert_eq!(long, cents(&r["long_term"]), "{name}");
        let disallowed: i64 = books
            .iter()
            .flat_map(|b| ["short_term", "long_term", "section_1256"].map(|t| &b[t]))
            .filter(|t| !t.is_null())
            .map(|t| cents(&t["wash_disallowed"]))
            .sum();
        assert_eq!(sum("wash_disallowed"), disallowed, "{name}");
        checked += 1;
    }
    assert!(checked > 0, "no household with trades");
}

#[test]
fn the_wage_lines_add_up_to_the_totals() {
    let mut lined = 0;
    for entry in std::fs::read_dir(households()).unwrap() {
        let dir = entry.unwrap().path();
        if !dir.is_dir() {
            continue;
        }
        let case: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("case.json")).unwrap()).unwrap();
        let year = case["tax_year"].as_u64().unwrap() as u16;
        let as_of = case["as_of"].as_str().unwrap();
        let got = tax_core::commands::estimate::estimate(&store_of(&dir.join("root")), year, as_of)
            .unwrap();
        let name = dir.display();
        let lines = got["income"]["wages_by_source"].as_array().unwrap();
        let sum = |key: &str| lines.iter().map(|l| cents(&l[key])).sum::<i64>();
        assert_eq!(sum("wages"), cents(&got["income"]["wages"]), "{name}");
        assert_eq!(
            sum("federal_withholding"),
            cents(&got["payments"]["federal_withholding_ytd"]),
            "{name}"
        );
        lined += usize::from(!lines.is_empty());
        // Box 3: every earner with a wage line has an entry, recorded or null.
        let box3 = got["income"]["social_security_wages"].as_array().unwrap();
        for l in lines {
            assert!(box3.iter().any(|e| e["earner"] == l["earner"]), "{name}");
        }
        for e in box3 {
            assert_eq!(
                e["recorded"],
                !e["social_security_wages"].is_null(),
                "{name}"
            );
        }
    }
    assert!(lined > 1, "too few households with wages");
}
