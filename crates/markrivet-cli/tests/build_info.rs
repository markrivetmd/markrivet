//! Exercise the build script against synthetic source distributions and checkouts.
#[allow(dead_code)]
#[path = "../build.rs"]
mod build_script;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const SOURCE: &str = "0123456789abcdef0123456789abcdef01234567";
static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "markrivet-build-info-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn crate_dir(&self, relative: &str) -> PathBuf {
        let dir = self.0.join(relative);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn git(&self, args: &[&str]) -> String {
        let mut cmd = Command::new("git");
        for (name, _) in
            std::env::vars_os().filter(|(name, _)| name.to_string_lossy().starts_with("GIT_"))
        {
            cmd.env_remove(name);
        }
        let out = cmd
            .current_dir(&self.0)
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().into()
    }

    fn init(&self) -> String {
        self.git(&["init", "-q"]);
        self.git(&["config", "user.name", "Synthetic Builder"]);
        self.git(&["config", "user.email", "builder@example.invalid"]);
        self.git(&["add", "."]);
        self.git(&["commit", "-qm", "Synthetic sources", "--allow-empty"]);
        self.git(&["rev-parse", "HEAD"])
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

fn metadata(dir: &Path, value: &str) {
    std::fs::write(dir.join(".cargo_vcs_info.json"), value).unwrap();
}

#[test]
fn package_metadata_wins_over_an_enclosing_repository() {
    let f = Fixture::new();
    let dir = f.crate_dir("packages/markrivet-cli");
    let enclosing = f.init();
    assert_ne!(enclosing, SOURCE);
    for (dirty, suffix) in [(false, ""), (true, "-dirty")] {
        metadata(
            &dir,
            &format!(
                r#"{{"git":{{"sha1":"{SOURCE}","dirty":{dirty}}},"path_in_vcs":"crates/markrivet-cli"}}"#
            ),
        );
        assert_eq!(
            build_script::build_commit(&dir),
            format!("{SOURCE}{suffix}")
        );
    }
    // Older Cargo metadata can omit the dirty flag.
    metadata(&dir, &format!(r#"{{"git":{{"sha1":"{SOURCE}"}}}}"#));
    assert_eq!(build_script::build_commit(&dir), SOURCE);
}

#[test]
fn malformed_package_metadata_never_borrows_a_commit() {
    let f = Fixture::new();
    let dir = f.crate_dir("crates/markrivet-cli");
    f.init();
    for value in [
        "{}",
        "not json",
        r#"{"git":{"sha1":"HEAD"}}"#,
        r#"{"git":{"sha1":"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"}}"#,
        &format!(r#"{{"git":{{"sha1":"{SOURCE}","dirty":"false"}}}}"#),
    ] {
        metadata(&dir, value);
        assert_eq!(build_script::build_commit(&dir), "unknown", "{value}");
    }
}

#[test]
fn exported_sources_use_archive_metadata_or_report_unknown() {
    let f = Fixture::new();
    f.init();
    let dir = f.crate_dir("export/crates/markrivet-cli");
    assert_eq!(build_script::build_commit(&dir), "unknown");
    let archival = f.0.join("export/.git_archival.txt");
    for value in ["$Format:%H$", "HEAD", ""] {
        std::fs::write(&archival, value).unwrap();
        assert_eq!(build_script::build_commit(&dir), "unknown");
    }
    std::fs::write(&archival, format!("{SOURCE}\n")).unwrap();
    assert_eq!(build_script::build_commit(&dir), SOURCE);
}

#[test]
fn checkout_and_linked_worktree_keep_the_dirty_suffix() {
    let f = Fixture::new();
    let dir = f.crate_dir("crates/markrivet-cli");
    std::fs::write(dir.join("Cargo.toml"), "synthetic manifest\n").unwrap();
    // Initializing a checkout from an export gives it its own HEAD and dirty state.
    std::fs::write(f.0.join(".git_archival.txt"), format!("{SOURCE}\n")).unwrap();
    let head = f.init();
    assert_eq!(build_script::build_commit(&dir), head);
    std::fs::write(dir.join("untracked.rs"), "// new source\n").unwrap();
    assert_eq!(build_script::build_commit(&dir), format!("{head}-dirty"));
    f.git(&["add", "."]);
    assert_eq!(build_script::build_commit(&dir), format!("{head}-dirty"));
    f.git(&["commit", "-qm", "More synthetic sources"]);
    let head = f.git(&["rev-parse", "HEAD"]);
    assert_eq!(build_script::build_commit(&dir), head);

    let linked = f.0.join("linked");
    f.git(&[
        "worktree",
        "add",
        "--detach",
        "-q",
        linked.to_str().unwrap(),
    ]);
    assert!(linked.join(".git").is_file());
    let dir = linked.join("crates/markrivet-cli");
    assert_eq!(build_script::build_commit(&dir), head);
    std::fs::write(dir.join("Cargo.toml"), "changed manifest\n").unwrap();
    assert_eq!(build_script::build_commit(&dir), format!("{head}-dirty"));
}

#[test]
fn cargo_rebuilds_when_an_archive_becomes_a_checkout() {
    let f = Fixture::new();
    let dir = f
        .crate_dir("crates/markrivet-cli/src")
        .parent()
        .unwrap()
        .to_owned();
    std::fs::write(f.0.join(".gitignore"), "/target/\n").unwrap();
    std::fs::write(
        f.0.join("Cargo.toml"),
        "[workspace]\nmembers=['crates/markrivet-cli']\nresolver='3'\n",
    )
    .unwrap();
    std::fs::write(f.0.join(".git_archival.txt"), format!("{SOURCE}\n")).unwrap();
    std::fs::write(dir.join("Cargo.toml"), "[package]\nname='build-info-probe'\nversion='0.0.0'\nedition='2024'\n[build-dependencies]\nserde_json='1'\n").unwrap();
    std::fs::write(dir.join("build.rs"), include_str!("../build.rs")).unwrap();
    std::fs::write(
        dir.join("src/main.rs"),
        "fn main() { println!(\"{}\", env!(\"RIVET_BUILD_COMMIT\")); }\n",
    )
    .unwrap();
    let build = || {
        let out = Command::new(env!("CARGO"))
            .current_dir(&f.0)
            .args(["build", "--offline", "--quiet", "--target-dir"])
            .arg(f.0.join("target"))
            .output()
            .unwrap();
        assert!(out.status.success(), "cargo build: {out:?}");
        let out = Command::new(f.0.join("target/debug/build-info-probe"))
            .output()
            .unwrap();
        assert!(out.status.success(), "probe: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    assert_eq!(build(), SOURCE);
    let head = f.init();
    assert_ne!(head, SOURCE);
    assert_eq!(build(), head);
    let probe = dir.join("src/untracked.rs");
    std::fs::write(&probe, "// synthetic untracked source\n").unwrap();
    assert_eq!(build(), format!("{head}-dirty"));
    std::fs::remove_file(probe).unwrap();
    assert_eq!(build(), head);
}
