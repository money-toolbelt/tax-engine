//! The data root as an input. The predecessor read its data root through a
//! store backend (a Drive mount, or the Drive API behind a cache); tax-core
//! does no I/O, so the data root arrives as a [`DataRoot`]: a read-only view
//! the caller backs with whatever it has. The collector backs it with Drive,
//! the browser with files it fetched, and the tests with [`MemoryRoot`].
//!
//! Paths are data-root-relative with `/` separators
//! (`estimates/2026-scenario.json`, `trades/2026/schw.json`), the layout of
//! the data contract.
//!
//! [`Backend`] keeps the predecessor's read API (`read_file`, `read_files`,
//! `list_entries`, `exists`, `display_path`), so the readers ported from it
//! run unchanged. It has no write path: nothing in tax-core writes.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::error::CliError;

/// A read-only view of a data root.
pub trait DataRoot {
    /// The file at `rel`, or `None` when there is none. An error is the data
    /// root not answering, never an absent file.
    fn read(&self, rel: &str) -> Result<Option<String>, CliError>;

    /// Every file under the directory `rel` (recursive), with paths relative
    /// to `rel`. A directory that is not there lists empty.
    fn list(&self, rel: &str) -> Result<Vec<FileEntry>, CliError>;

    /// How `rel` is named to a person: in a warning, or the estimate's
    /// `scenario_path`.
    fn display_path(&self, rel: &str) -> String;

    /// Tests only: put a file in place, as the predecessor's tests wrote
    /// through their store.
    #[cfg(test)]
    fn write(&self, rel: &str, _content: &str) -> Result<(), CliError> {
        Err(CliError::Other(format!(
            "{rel}: this data root is read-only"
        )))
    }
}

/// A file in the data root: its path relative to the directory listed, and
/// what the reader knows about it without reading it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub rel: String,
    pub size: Option<u64>,
    /// Last-modified time, Unix seconds, when the reader has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<i64>,
    /// The content's MD5, lowercase hex, when the reader has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
}

/// A data root held in memory: data-root-relative path to file contents.
#[derive(Debug, Clone, Default)]
pub struct MemoryRoot {
    files: BTreeMap<String, String>,
    display_root: String,
}

impl MemoryRoot {
    /// A data root holding `files`, each keyed by its data-root-relative
    /// path. A leading `/` or `./` on a key is dropped; of two keys that name
    /// the same path that way, the later one is kept. [`MemoryRoot::from_json`]
    /// refuses such a pair instead.
    pub fn new(files: impl IntoIterator<Item = (String, String)>) -> Self {
        MemoryRoot {
            files: files.into_iter().map(|(k, v)| (normalize(&k), v)).collect(),
            display_root: String::new(),
        }
    }

    /// Name paths to a person under `root` (`<root>/estimates/…`). Without
    /// one, a path is shown in its data-root-relative form.
    pub fn with_display_root(mut self, root: impl Into<String>) -> Self {
        self.display_root = root.into().trim_end_matches('/').to_string();
        self
    }

    /// Parse `{"<path>": "<contents>", …}`, the shape the browser hands
    /// over. A value that is not a string is kept as its JSON text, so a
    /// caller may pass parsed JSON files as they are. A `null` value is a
    /// file that is not there: a fetch that found nothing reads as absent,
    /// not as a file holding the text `null`. Two keys that name the same
    /// path (`a.json` and `./a.json`) are refused, since either could win.
    pub fn from_json(files_json: &str) -> Result<Self, CliError> {
        let v: serde_json::Value = serde_json::from_str(files_json)
            .map_err(|e| CliError::Usage(format!("the files map is not JSON: {e}")))?;
        let obj = v.as_object().ok_or_else(|| {
            CliError::Usage("the files map must be a JSON object of path to contents".into())
        })?;
        let mut files = BTreeMap::new();
        for (k, v) in obj {
            let text = match v {
                serde_json::Value::Null => continue,
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let rel = normalize(k);
            if files.insert(rel.clone(), text).is_some() {
                return Err(CliError::Usage(format!(
                    "the files map names `{rel}` twice"
                )));
            }
        }
        Ok(MemoryRoot {
            files,
            display_root: String::new(),
        })
    }
}

fn normalize(rel: &str) -> String {
    rel.trim_start_matches("./")
        .trim_start_matches('/')
        .to_string()
}

impl DataRoot for MemoryRoot {
    fn read(&self, rel: &str) -> Result<Option<String>, CliError> {
        Ok(self.files.get(&normalize(rel)).cloned())
    }

    fn list(&self, rel: &str) -> Result<Vec<FileEntry>, CliError> {
        let dir = normalize(rel);
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{}/", dir.trim_end_matches('/'))
        };
        Ok(self
            .files
            .iter()
            .filter_map(|(path, text)| {
                path.strip_prefix(&prefix).map(|r| FileEntry {
                    rel: r.to_string(),
                    size: Some(text.len() as u64),
                    modified: None,
                    hash: None,
                })
            })
            .collect())
    }

    fn display_path(&self, rel: &str) -> String {
        match (self.display_root.is_empty(), rel.is_empty()) {
            (true, _) => rel.to_string(),
            (false, true) => self.display_root.clone(),
            (false, false) => format!("{}/{rel}", self.display_root),
        }
    }
}

/// The data root a [`crate::store::Store`] and the ported readers read
/// through. It wraps any [`DataRoot`] and keeps the predecessor's read API.
#[derive(Clone)]
pub struct Backend(Arc<dyn DataRoot + Send + Sync>);

impl Backend {
    pub fn new(root: impl DataRoot + Send + Sync + 'static) -> Self {
        Backend(Arc::new(root))
    }

    pub fn display_path(&self, rel: &str) -> String {
        self.0.display_path(rel)
    }

    pub fn read_file(&self, rel: &str) -> Result<Option<String>, CliError> {
        self.0.read(rel)
    }

    /// [`Backend::read_file`] for many files, in `rels` order; the first
    /// that fails fails the read.
    pub fn read_files(&self, rels: &[String]) -> Result<Vec<Option<String>>, CliError> {
        rels.iter().map(|rel| self.read_file(rel)).collect()
    }

    /// The predecessor batched a run's reads here. A data root handed over
    /// whole has nothing to batch.
    pub fn prefetch(&self, _rels: &[String]) {}

    /// Whether `rel` is a file, or a directory with a file under it.
    pub fn exists(&self, rel: &str) -> Result<bool, CliError> {
        if self.read_file(rel)?.is_some() {
            return Ok(true);
        }
        Ok(!self.list_entries(rel)?.is_empty())
    }

    /// All files under `rel`, as paths relative to `rel`, recursive.
    pub fn list_files_recursive(&self, rel: &str) -> Result<Vec<String>, CliError> {
        Ok(self.list_entries(rel)?.into_iter().map(|e| e.rel).collect())
    }

    /// The same listing, with what the reader knows of each file, sorted by
    /// path.
    pub fn list_entries(&self, rel: &str) -> Result<Vec<FileEntry>, CliError> {
        let mut entries = self.0.list(rel)?;
        entries.sort_by(|a, b| a.rel.cmp(&b.rel));
        Ok(entries)
    }
}

#[cfg(test)]
impl Backend {
    /// A data root over a directory on disk, for the ported tests that
    /// build one in a temporary directory.
    #[allow(non_snake_case)]
    pub fn Mount(dir: std::path::PathBuf) -> Self {
        Backend::new(TestDir(dir))
    }

    pub fn write_file(&self, rel: &str, content: &str) -> Result<(), CliError> {
        self.0.write(rel, content)
    }
}

/// A directory on disk as a data root: tests only.
#[cfg(test)]
struct TestDir(std::path::PathBuf);

#[cfg(test)]
impl DataRoot for TestDir {
    fn read(&self, rel: &str) -> Result<Option<String>, CliError> {
        match std::fs::read(self.0.join(rel)) {
            Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::IsADirectory => Ok(None),
            Err(e) => Err(store_fault(format!("reading {rel}: {e}"))),
        }
    }

    fn list(&self, rel: &str) -> Result<Vec<FileEntry>, CliError> {
        fn walk(base: &std::path::Path, dir: &std::path::Path, out: &mut Vec<FileEntry>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(base, &path, out);
                } else {
                    out.push(FileEntry {
                        rel: path
                            .strip_prefix(base)
                            .unwrap()
                            .to_string_lossy()
                            .replace('\\', "/"),
                        size: entry.metadata().ok().map(|m| m.len()),
                        modified: None,
                        hash: None,
                    });
                }
            }
        }
        let base = self.0.join(rel);
        let mut out = Vec::new();
        walk(&base, &base, &mut out);
        Ok(out)
    }

    fn display_path(&self, rel: &str) -> String {
        if rel.is_empty() {
            self.0.display().to_string()
        } else {
            self.0.join(rel).display().to_string()
        }
    }

    fn write(&self, rel: &str, content: &str) -> Result<(), CliError> {
        let path = self.0.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| CliError::Other(e.to_string()))?;
        }
        std::fs::write(path, content).map_err(|e| CliError::Other(e.to_string()))
    }
}

const STORE_FAULT: &str = "the data root did not answer: ";

/// The data root not answering for a reason of its own reader. This keeps
/// the predecessor's shape, `Other` with a fixed prefix (exit code 1), not
/// `Upstream`: the message flows into the notes of the estimate DTO, which
/// must read as the predecessor's did. [`is_failed_read`] recognises both.
pub fn store_fault(detail: String) -> CliError {
    CliError::Other(format!("{STORE_FAULT}{detail}"))
}

/// Whether `e` is the data root not answering a read ([`store_fault`], or a
/// reader's `Upstream`), as opposed to a file that came back and does not
/// parse, which reads the same on every run.
pub fn is_failed_read(e: &CliError) -> bool {
    match e {
        CliError::Upstream(_) => true,
        CliError::Other(message) => message.starts_with(STORE_FAULT),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> MemoryRoot {
        MemoryRoot::new([
            ("estimates/2026-scenario.json".to_string(), "{}".to_string()),
            ("trades/2026/a.json".to_string(), "[1]".to_string()),
            ("/trades/2026/b.json".to_string(), "[2]".to_string()),
        ])
    }

    #[test]
    fn reads_and_lists_relative_paths() {
        let b = Backend::new(root());
        assert_eq!(
            b.read_file("estimates/2026-scenario.json").unwrap(),
            Some("{}".into())
        );
        assert_eq!(b.read_file("estimates/2027-scenario.json").unwrap(), None);
        assert_eq!(
            b.list_files_recursive("trades").unwrap(),
            vec!["2026/a.json", "2026/b.json"]
        );
        assert!(b.list_files_recursive("absent").unwrap().is_empty());
        assert!(b.exists("trades/2026").unwrap());
        assert!(!b.exists("trades/2025").unwrap());
    }

    #[test]
    fn display_paths_name_the_root_when_given() {
        assert_eq!(root().display_path("a/b.json"), "a/b.json");
        let r = root().with_display_root("/data/");
        assert_eq!(r.display_path("a/b.json"), "/data/a/b.json");
        assert_eq!(r.display_path(""), "/data");
    }

    #[test]
    fn from_json_takes_text_or_parsed_files() {
        let r = MemoryRoot::from_json(r#"{"a.json": "{\"x\":1}", "b.json": {"y": 2}}"#).unwrap();
        assert_eq!(r.read("a.json").unwrap().unwrap(), "{\"x\":1}");
        assert_eq!(r.read("b.json").unwrap().unwrap(), "{\"y\":2}");
        assert!(MemoryRoot::from_json("[1]").is_err());
    }

    #[test]
    fn from_json_reads_null_as_absent_and_refuses_a_path_named_twice() {
        let r = MemoryRoot::from_json(r#"{"a.json": null, "b.json": "{}"}"#).unwrap();
        assert_eq!(r.read("a.json").unwrap(), None);
        let listed: Vec<String> = r.list("").unwrap().into_iter().map(|e| e.rel).collect();
        assert_eq!(listed, ["b.json"]);
        let err = MemoryRoot::from_json(r#"{"a.json": "1", "./a.json": "2"}"#).unwrap_err();
        assert!(err.to_string().contains("`a.json` twice"), "{err}");
    }

    #[test]
    fn failed_reads_are_told_from_bad_files() {
        assert!(is_failed_read(&store_fault("x".into())));
        assert!(is_failed_read(&CliError::Upstream("x".into())));
        assert!(!is_failed_read(&CliError::Usage("x".into())));
    }
}
