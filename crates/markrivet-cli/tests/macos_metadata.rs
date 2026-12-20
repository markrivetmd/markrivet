//! What a replacement carries on macOS, and the refusals that leave nothing
//! behind: extended attributes, access lists and file flags.
#![cfg(target_os = "macos")]
mod common;
use common::*;
use serde_json::{Value, json};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;

const DOC: &str = "notes.md";

fn doc(root: &Path, rel: &str) {
    std::fs::write(root.join(rel), "# Plan\n\nText.\n").unwrap();
}

fn append_request(root: &Path, rel: &str) -> Value {
    let (_, map) = rivet(root, "map", json!({"path": rel}));
    json!({"path": rel, "select": {"kind": "heading_path", "path": ["Plan"]},
           "guard": map["outline"][0]["revision"], "content": "Added."})
}

fn append(root: &Path, rel: &str) -> (i32, Value) {
    rivet(root, "append", append_request(root, rel))
}

fn tool(program: &str, args: &[&str], path: &Path) {
    let out = Command::new(program).args(args).arg(path).output().unwrap();
    assert!(out.status.success(), "{program} {args:?}: {out:?}");
}

fn shown(program: &str, args: &[&str], path: &Path) -> String {
    let out = Command::new(program).args(args).arg(path).output().unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn attributes(path: &Path) -> String {
    shown("xattr", &["-l"], path)
}

fn access_list(path: &Path) -> String {
    shown("ls", &["-le"], path)
        .lines()
        .skip(1)
        .collect::<Vec<_>>()
        .join("\n")
}

fn temporaries(root: &Path, dir: &str) -> Vec<String> {
    std::fs::read_dir(root.join(dir))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".tmp"))
        .collect()
}

fn refuses_untouched(root: &Path, rel: &str, code: &str, message: &str) {
    let before = std::fs::read(root.join(rel)).unwrap();
    let inode = std::fs::metadata(root.join(rel)).unwrap().ino();
    let (exit, out) = append(root, rel);
    assert_eq!(exit, 2, "{out}");
    assert_eq!(out["error"]["code"], code, "{out}");
    assert!(
        out["error"]["message"].as_str().unwrap().contains(message),
        "{out}"
    );
    assert_eq!(std::fs::read(root.join(rel)).unwrap(), before);
    assert_eq!(std::fs::metadata(root.join(rel)).unwrap().ino(), inode);
    let dir = Path::new(rel).parent().unwrap().to_str().unwrap();
    assert_eq!(temporaries(root, dir), Vec::<String>::new());
}

#[test]
fn attributes_an_access_list_and_flags_are_carried_to_the_replacement() {
    let root = project("macos-carried");
    let path = root.join(DOC);
    doc(&root, DOC);
    tool(
        "xattr",
        &["-w", "com.apple.quarantine", "0081;00000000;Safari;"],
        &path,
    );
    tool(
        "xattr",
        &["-w", "com.apple.TextEncoding", "utf-8;134217984"],
        &path,
    );
    tool("chmod", &["+a", "everyone allow readattr"], &path);
    tool("chflags", &["hidden"], &path);
    let (attrs, list) = (attributes(&path), access_list(&path));
    let inode = std::fs::metadata(&path).unwrap().ino();
    let (exit, out) = append(&root, DOC);
    assert_eq!(exit, 0, "{out}");
    assert_ne!(
        std::fs::metadata(&path).unwrap().ino(),
        inode,
        "not replaced"
    );
    assert!(read(&root, DOC).ends_with("Added.\n"));
    assert_eq!(attributes(&path), attrs);
    assert_eq!(access_list(&path), list);
    assert!(list.contains("allow readattr"), "{list}");
    assert_eq!(shown("stat", &["-f", "%Xf"], &path).trim(), "8000");
    assert_eq!(temporaries(&root, ""), Vec::<String>::new());
}

#[test]
fn immutable_and_undeletable_files_refuse_and_leave_nothing() {
    let root = project("macos-locked");
    doc(&root, "locked.md");
    tool("chflags", &["uchg"], &root.join("locked.md"));
    refuses_untouched(
        &root,
        "locked.md",
        "path_rejected",
        "immutable or append-only",
    );
    tool("chflags", &["nouchg"], &root.join("locked.md"));
    // The rename over it is a deletion, which the list denies. The temporary
    // file carries the same list, and is still removed.
    doc(&root, "kept.md");
    tool(
        "chmod",
        &["+a", "everyone deny delete"],
        &root.join("kept.md"),
    );
    refuses_untouched(&root, "kept.md", "io", "rename");
    tool("chmod", &["-N"], &root.join("kept.md"));
}

#[test]
fn a_list_the_directory_would_add_refuses_and_its_temporary_file_is_removed() {
    let root = project("macos-inherited");
    std::fs::create_dir(root.join("inh")).unwrap();
    doc(&root, "inh/old.md");
    // New files here inherit a list that denies reading and deleting them.
    tool(
        "chmod",
        &["+a", "everyone deny read,delete,file_inherit,only_inherit"],
        &root.join("inh"),
    );
    refuses_untouched(
        &root,
        "inh/old.md",
        "path_rejected",
        "reads back differently",
    );
    tool("chmod", &["-N"], &root.join("inh"));
}

#[test]
fn an_attribute_changed_while_the_write_is_prepared_refuses() {
    let root = project("macos-race");
    let path = root.join(DOC);
    doc(&root, DOC);
    let before = std::fs::read(&path).unwrap();
    let pause = Pause::new(&root, "before_rename");
    let home = root.with_extension("git-home");
    std::fs::create_dir_all(&home).unwrap();
    let env = [("HOME", home.display().to_string()), pause.env()];
    let request = append_request(&root, DOC);
    let child = pause.wait_for(spawn(&root, "append", &request, &env));
    tool("xattr", &["-w", "com.example.tag", "changed"], &path);
    std::fs::write(pause.dir.join("before_rename.go"), "").unwrap();
    let (exit, out) = finish(child);
    assert_eq!(exit, 2, "{out}");
    assert_eq!(out["error"]["code"], "external_change", "{out}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(attributes(&path).contains("com.example.tag: changed"));
    assert_eq!(temporaries(&root, ""), Vec::<String>::new());
}
