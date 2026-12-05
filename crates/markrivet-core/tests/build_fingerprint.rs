//! Dependency-only changes must invalidate captured replay across build layouts.
#[allow(dead_code)]
#[path = "../build.rs"]
mod build_script;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "markrivet-fingerprint-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join("crates/core/src")).unwrap();
        std::fs::write(root.join("Cargo.toml"), "parser = '1'\n").unwrap();
        std::fs::write(root.join("Cargo.lock"), "resolved parser 1\n").unwrap();
        std::fs::write(
            root.join("crates/core/Cargo.toml"),
            "parser.workspace = true\n",
        )
        .unwrap();
        std::fs::write(root.join("crates/core/build.rs"), "// synthetic builder\n").unwrap();
        std::fs::write(root.join("crates/core/src/lib.rs"), "// synthetic core\n").unwrap();
        Self(root)
    }

    fn fingerprint(&self) -> String {
        build_script::fingerprint(&self.0.join("crates/core"))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn workspace_dependency_declarations_and_resolution_change_the_identity() {
    let f = Fixture::new();
    let original = f.fingerprint();
    std::fs::write(f.0.join("Cargo.toml"), "parser = '2'\n").unwrap();
    let changed_declaration = f.fingerprint();
    assert_ne!(original, changed_declaration);
    std::fs::write(f.0.join("Cargo.lock"), "resolved parser 2\n").unwrap();
    assert_ne!(changed_declaration, f.fingerprint());
}

#[test]
fn normalized_packages_use_their_own_manifest_and_lockfile() {
    let f = Fixture::new();
    let dir = f.0.join("crates/core");
    std::fs::write(dir.join("Cargo.toml.orig"), "original manifest\n").unwrap();
    std::fs::write(dir.join("Cargo.toml"), "parser = '1'\n").unwrap();
    std::fs::write(dir.join("Cargo.lock"), "resolved parser 1\n").unwrap();
    let original = f.fingerprint();
    // An enclosing workspace is unrelated to the packaged crate.
    std::fs::write(f.0.join("Cargo.toml"), "unrelated manifest\n").unwrap();
    std::fs::write(f.0.join("Cargo.lock"), "unrelated resolution\n").unwrap();
    assert_eq!(original, f.fingerprint());
    std::fs::write(dir.join("Cargo.toml"), "parser = '2'\n").unwrap();
    let changed_declaration = f.fingerprint();
    assert_ne!(original, changed_declaration);
    std::fs::write(dir.join("Cargo.lock"), "resolved parser 2\n").unwrap();
    assert_ne!(changed_declaration, f.fingerprint());
}
