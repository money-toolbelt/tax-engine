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
    assert!(
        !names.is_empty(),
        "no households under {}",
        households().display()
    );
    for dir in names {
        let name = dir.file_name().unwrap().to_string_lossy().to_string();
        let case: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("case.json")).unwrap()).unwrap();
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
            let path = dir.join("expected").join(format!("{mode}.json"));
            let want: Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let (got, want) = (
                serde_json::to_string_pretty(&got).unwrap(),
                serde_json::to_string_pretty(&want).unwrap(),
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
