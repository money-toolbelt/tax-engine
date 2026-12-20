//! Print the estimate DTO for a data root on disk, as `tax estimate --json
//! --year <year> --as-of <date>` printed it:
//!
//! ```sh
//! cargo run -p tax-core --example estimate_dir -- <data-root> <year> <as-of>
//! ```
//!
//! A development aid: tax-core itself reads no files, so this example walks
//! the directory into a `MemoryRoot` first.

use std::path::Path;

use tax_core::drive::{Backend, MemoryRoot};
use tax_core::store::Store;

/// Every file under `dir`, keyed by its path relative to `root`. A
/// directory or file that cannot be read, or a file that is not UTF-8, is an
/// error naming its path.
fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries {
        let path = entry.map_err(|e| format!("{}: {e}", dir.display()))?.path();
        if path.is_dir() {
            walk(root, &path, out)?;
        } else {
            let text =
                std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let rel = path
                .strip_prefix(root)
                .map_err(|e| format!("{}: {e}", path.display()))?
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, text));
        }
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 4 {
        eprintln!("usage: estimate_dir <data-root> <year> <as-of>");
        std::process::exit(2);
    }
    let root = Path::new(&args[1]);
    let Ok(year) = args[2].parse::<u16>() else {
        eprintln!("error: `{}` is not a tax year", args[2]);
        std::process::exit(2);
    };
    let mut files = Vec::new();
    if let Err(e) = walk(root, root, &mut files) {
        eprintln!("error: reading the data root: {e}");
        std::process::exit(1);
    }
    let store = Store::new(Backend::new(MemoryRoot::new(files)));
    match tax_core::commands::estimate::estimate(&store, year, &args[3]) {
        Ok(v) => println!("{}", serde_json::to_string_pretty(&v).unwrap()),
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(e.exit_code());
        }
    }
}
