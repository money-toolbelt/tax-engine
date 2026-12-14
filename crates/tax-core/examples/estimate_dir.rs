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

fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(root, &path, out);
        } else if let Ok(bytes) = std::fs::read(&path) {
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, String::from_utf8_lossy(&bytes).into_owned()));
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 4 {
        eprintln!("usage: estimate_dir <data-root> <year> <as-of>");
        std::process::exit(2);
    }
    let root = Path::new(&args[1]);
    let year: u16 = args[2].parse().expect("a tax year");
    let mut files = Vec::new();
    walk(root, root, &mut files);
    let store = Store::new(Backend::new(MemoryRoot::new(files)));
    match tax_core::commands::estimate::estimate(&store, year, &args[3]) {
        Ok(v) => println!("{}", serde_json::to_string_pretty(&v).unwrap()),
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(e.exit_code());
        }
    }
}
