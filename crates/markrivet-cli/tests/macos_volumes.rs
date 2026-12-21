//! An exFAT volume on macOS: it has no rename that refuses to replace, and it
//! changes a file's inode number, so creation refuses and nothing is committed.
#![cfg(target_os = "macos")]
mod common;
use common::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

/// A mounted exFAT disk image, detached when dropped.
struct Volume(PathBuf);

impl Volume {
    fn new(root: &Path) -> Volume {
        let image = root.with_extension("dmg");
        let at = root.with_extension("volume");
        std::fs::create_dir(&at).unwrap();
        hdiutil(&[
            "create",
            "-size",
            "20m",
            "-fs",
            "ExFAT",
            "-volname",
            "RIVETTEST",
            image.to_str().unwrap(),
        ]);
        hdiutil(&[
            "attach",
            "-nobrowse",
            "-mountpoint",
            at.to_str().unwrap(),
            image.to_str().unwrap(),
        ]);
        Volume(at)
    }
}

impl Drop for Volume {
    fn drop(&mut self) {
        let _ = Command::new("hdiutil")
            .args(["detach", "-force"])
            .arg(&self.0)
            .output();
    }
}

fn hdiutil(args: &[&str]) {
    let out = Command::new("hdiutil").args(args).output().unwrap();
    assert!(out.status.success(), "hdiutil {args:?}: {out:?}");
}

fn append(root: &Path) -> (i32, Value) {
    let (_, map) = rivet(root, "map", json!({"path": "notes.md"}));
    rivet(
        root,
        "append",
        json!({"path": "notes.md", "select": {"kind": "heading_path", "path": ["Plan"]},
               "guard": map["outline"][0]["revision"], "content": "Added."}),
    )
}

#[test]
fn exfat_replaces_but_neither_creates_nor_commits() {
    let fixture = project("macos-exfat");
    let home = fixture.with_extension("home");
    std::fs::create_dir_all(&home).unwrap();
    let volume = Volume::new(&fixture);
    let root = volume.0.join("p");
    std::fs::create_dir_all(root.join(".rivet")).unwrap();
    let git = |args: &[&str]| {
        let out = git_command(&root, &home, args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let policy = |on_dirty: &str| {
        std::fs::write(
            root.join(".rivet/project.json"),
            json!({"git": {"commit": "per-write", "on_dirty": on_dirty}}).to_string(),
        )
        .unwrap();
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.name", "Tester"]);
    git(&["config", "user.email", "tester@example.invalid"]);
    std::fs::write(root.join("notes.md"), "# Plan\n\nText.\n").unwrap();
    policy("refuse");
    git(&["add", "-A"]);
    git(&["commit", "-qm", "init"]);
    let head = git(&["rev-parse", "HEAD"]);

    // Refused before the file is touched.
    let (exit, out) = append(&root);
    assert_eq!(exit, 2, "{out}");
    assert_eq!(out["error"]["code"], "commit_refused", "{out}");
    assert_eq!(read(&root, "notes.md"), "# Plan\n\nText.\n");
    let create = || {
        rivet(
            &root,
            "create",
            json!({"path": "new.md", "content": "# New\n"}),
        )
    };
    let (exit, out) = create();
    assert_eq!(exit, 2, "{out}");
    assert_eq!(out["error"]["code"], "commit_refused", "{out}");

    // The write lands, uncommitted, and leaves no lock or record.
    policy("skip");
    let (exit, out) = append(&root);
    assert_eq!(exit, 0, "{out}");
    assert_eq!(out["commit"]["status"], "ineligible", "{out}");
    assert_eq!(out["commit"]["reason"], "unsupported_layout", "{out}");
    assert_eq!(read(&root, "notes.md"), "# Plan\n\nText.\n\nAdded.\n");
    assert_eq!(git(&["rev-parse", "HEAD"]), head);
    assert!(!root.join(".git/index.lock").exists());
    let before = read(&root, "notes.md");
    let (exit, out) = rivet(&root, "adopt", json!({"path": "notes.md"}));
    assert_eq!(exit, 2, "{out}");
    assert_eq!(out["error"]["code"], "commit_refused", "{out}");
    assert_eq!(read(&root, "notes.md"), before);
    let records = std::fs::read_dir(root.join(".rivet/pending")).map_or(0, Iterator::count);
    assert_eq!(records, 0);

    // Creation cannot promise to replace nothing.
    std::fs::write(root.join(".rivet/project.json"), "{}").unwrap();
    let (exit, out) = create();
    assert_eq!(exit, 2, "{out}");
    assert_eq!(out["error"]["code"], "io", "{out}");
    let left: Vec<_> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.contains("new.md"))
        .collect();
    assert_eq!(left, Vec::<String>::new());
}
