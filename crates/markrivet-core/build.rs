use sha2::{Digest, Sha256};
use std::path::Path;

pub(crate) fn fingerprint(dir: &Path) -> String {
    // Cargo normalizes a packaged manifest and includes its lockfile. In a
    // checkout, dependency declarations and resolution live at the workspace root.
    let mut paths = vec![dir.join("Cargo.toml"), dir.join("build.rs")];
    if dir.join("Cargo.toml.orig").is_file() {
        paths.push(dir.join("Cargo.lock"));
    } else {
        paths.extend([dir.join("../../Cargo.toml"), dir.join("../../Cargo.lock")]);
    }
    fn collect(root: &Path, paths: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(root).expect("core sources") {
            let path = entry.expect("source entry").path();
            if path.is_dir() {
                collect(&path, paths);
            } else if path.extension().is_some_and(|e| e == "rs") {
                paths.push(path);
            }
        }
    }
    collect(&dir.join("src"), &mut paths);
    paths.sort();
    for path in &paths {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    paths
        .iter()
        .map(|path| {
            let bytes = std::fs::read(path).unwrap_or_else(|error| {
                panic!(
                    "cannot read core fingerprint input {}: {error}",
                    path.display()
                )
            });
            format!("{:x}", Sha256::digest(bytes))
        })
        .collect::<Vec<_>>()
        .join(".")
}

fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets it");
    println!(
        "cargo:rustc-env=RIVET_BUILD_FINGERPRINT={}",
        fingerprint(Path::new(&dir))
    );
}
