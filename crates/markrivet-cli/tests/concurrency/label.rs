//! Replacement carries a file's SELinux label. Setting `security.selinux`
//! needs SELinux or privilege, so `RIVET_TEST_LABEL` names a `user.` attribute
//! that stands in for it; the engine's path is the same for either name.
use super::move_fixture::{A, B, MoveStore};
use super::*;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

const LABEL: &str = "user.rivet-test-label";
const OWN: &str = "system_u:object_r:synthetic_own_t:s0\0";
const OTHER: &str = "system_u:object_r:synthetic_other_t:s0\0";

pub(super) fn label_env() -> (&'static str, String) {
    ("RIVET_TEST_LABEL", LABEL.into())
}

pub(super) fn try_set(path: &Path, name: &str, value: &[u8]) -> std::io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes()).unwrap();
    let name = CString::new(name).unwrap();
    // SAFETY: terminated path and name, and a readable value of this length.
    let ret = unsafe {
        libc::setxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
        )
    };
    if ret == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn set_label(path: &Path, label: &str) {
    try_set(path, LABEL, label.as_bytes()).unwrap();
}

fn remove_label(path: &Path) {
    let path = CString::new(path.as_os_str().as_bytes()).unwrap();
    let name = CString::new(LABEL).unwrap();
    // SAFETY: both strings are terminated.
    assert_eq!(
        unsafe { libc::removexattr(path.as_ptr(), name.as_ptr()) },
        0
    );
}

fn label(path: &Path) -> Option<String> {
    let path = CString::new(path.as_os_str().as_bytes()).unwrap();
    let name = CString::new(LABEL).unwrap();
    let mut value = vec![0u8; 4096];
    // SAFETY: terminated strings and a writable buffer of this length.
    let len = unsafe {
        libc::getxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        )
    };
    let Ok(len) = usize::try_from(len) else {
        let e = std::io::Error::last_os_error();
        assert_eq!(e.raw_os_error(), Some(libc::ENODATA), "{e}");
        return None;
    };
    value.truncate(len);
    Some(String::from_utf8(value).unwrap())
}

/// A refused write: same inode, bytes and guards, and no temporary file.
pub(super) fn assert_untouched(root: &Path, inode: u64, before: &str, guards: &[(String, String)]) {
    assert_eq!(read(root, WIDGETS), before);
    assert_eq!(std::fs::metadata(root.join(WIDGETS)).unwrap().ino(), inode);
    assert!(temp_files(root).is_empty(), "{:?}", temp_files(root));
    for (id, guard) in guards {
        assert_eq!(&item_guard(root, WIDGETS, id), guard);
    }
}

pub(super) fn guards(root: &Path, open: &[(String, String, String)]) -> Vec<(String, String)> {
    open.iter()
        .map(|a| (a.1.clone(), item_guard(root, WIDGETS, &a.1)))
        .collect()
}

#[test]
fn replacement_carries_the_label_before_content_and_before_publication() {
    let (root, open) = stamped("label-carried");
    let path = root.join(WIDGETS);
    set_label(&path, OWN);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    let before = read(&root, WIDGETS);
    let held = guards(&root, &open);
    let temp = |root: &Path| {
        let temps = temp_files(root);
        assert_eq!(temps.len(), 1, "{temps:?}");
        root.join("tracking").join(&temps[0])
    };

    let empty = Pause::new(&root, "label_applied");
    let ready = Pause::new(&root, "before_rename");
    // Both points pause through one directory, named by the first.
    let env = (
        "RIVET_TEST_PAUSE",
        format!("label_applied,before_rename:{}", empty.dir.display()),
    );
    let ready = Pause {
        dir: empty.dir.clone(),
        ..ready
    };
    let first = empty.wait_for(spawn(
        &root,
        "set",
        &set_item(&held[0].0, &held[0].1, "[x] **Ship.** By the first."),
        &[env, label_env()],
    ));
    assert_eq!(label(&temp(&root)).as_deref(), Some(OWN));
    assert_eq!(std::fs::read(temp(&root)).unwrap(), b"");
    empty.release();
    ready.wait();
    // Staged whole under the label, with the target still the old file.
    assert_eq!(label(&temp(&root)).as_deref(), Some(OWN));
    assert!(
        std::fs::read_to_string(temp(&root))
            .unwrap()
            .contains("By the first.")
    );
    assert_eq!(read(&root, WIDGETS), before);
    assert_eq!(label(&path).as_deref(), Some(OWN));

    // A second process queues on the lock and then replaces the replacement.
    let second = spawn(
        &root,
        "set",
        &set_item(&held[1].0, &held[1].1, "[x] **Next.** By the second."),
        &[label_env()],
    );
    ready.release();
    for writer in [first, second] {
        let (code, out) = finish(writer);
        assert_eq!(code, 0, "{out}");
        assert_eq!(out["status"], "applied", "{out}");
    }
    let after = read(&root, WIDGETS);
    assert!(after.contains("By the first.") && after.contains("By the second."));
    assert_eq!(
        after.split_once("## Action").unwrap().0,
        before.split_once("## Action").unwrap().0
    );
    assert_eq!(
        after.split_once("## Notes").unwrap().1,
        before.split_once("## Notes").unwrap().1
    );
    assert_eq!(label(&path).as_deref(), Some(OWN));
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
        0o640
    );
    assert!(temp_files(&root).is_empty());
    // Every stay still resolves after both replacements.
    for (id, _) in &held {
        item_guard(&root, WIDGETS, id);
    }
}

#[test]
fn a_label_that_cannot_be_read_or_applied_refuses_the_write() {
    let (root, open) = stamped("label-refused");
    let path = root.join(WIDGETS);
    set_label(&path, OWN);
    let before = read(&root, WIDGETS);
    let inode = std::fs::metadata(&path).unwrap().ino();
    let held = guards(&root, &open);
    let request = set_item(&held[0].0, &held[0].1, "[x] Must not publish.");
    // Reads, in order: the original, the new temporary file, the temporary
    // file once labelled, the original again before the rename.
    for (fault, message) in [
        ("label_read@1=EACCES", "cannot be read"),
        ("label_read@2=EACCES", "cannot be read"),
        ("label_apply=EPERM", "cannot be given to the replacement"),
        ("label_apply=EACCES", "cannot be given to the replacement"),
        ("label_read@3=EACCES", "cannot be read"),
        ("label_read@4=EACCES", "cannot be read"),
    ] {
        let (code, out) = finish(spawn(
            &root,
            "set",
            &request,
            &[label_env(), ("RIVET_TEST_FAULT", fault.into())],
        ));
        assert_eq!(code, 2, "{fault}: {out}");
        assert_eq!(out["error"]["code"], "path_rejected", "{fault}: {out}");
        assert!(
            out["error"]["message"].as_str().unwrap().contains(message),
            "{fault}: {out}"
        );
        assert_untouched(&root, inode, &before, &held);
        assert_eq!(label(&path).as_deref(), Some(OWN));
    }
    // The same request succeeds once nothing refuses it.
    let (code, out) = finish(spawn(&root, "set", &request, &[label_env()]));
    assert_eq!(code, 0, "{out}");
    assert_eq!(label(&path).as_deref(), Some(OWN));
}

#[test]
fn a_label_changed_while_a_write_is_prepared_refuses_and_is_kept() {
    for (from, to) in [
        (Some(OWN), Some(OTHER)),
        (Some(OWN), None),
        (None, Some(OTHER)),
    ] {
        let (root, open) = stamped("label-changed");
        let path = root.join(WIDGETS);
        if let Some(from) = from {
            set_label(&path, from);
        }
        let before = read(&root, WIDGETS);
        let inode = std::fs::metadata(&path).unwrap().ino();
        let held = guards(&root, &open);
        let pause = Pause::new(&root, "before_rename");
        let request = set_item(&held[0].0, &held[0].1, "[x] **Ship.** Later.");
        let writer = pause.wait_for(spawn(&root, "set", &request, &[pause.env(), label_env()]));
        match to {
            Some(to) => set_label(&path, to),
            None => remove_label(&path),
        }
        pause.release();
        let (code, out) = finish(writer);
        assert_eq!(code, 2, "{from:?} -> {to:?}: {out}");
        assert_eq!(out["error"]["code"], "external_change", "{out}");
        assert!(
            out["error"]["message"].as_str().unwrap().contains("label"),
            "{out}"
        );
        assert_untouched(&root, inode, &before, &held);
        assert_eq!(label(&path).as_deref(), to);
        // A retry works from the label that is there now.
        let (code, out) = finish(spawn(&root, "set", &request, &[label_env()]));
        assert_eq!(code, 0, "{out}");
        assert_eq!(label(&path).as_deref(), to);
    }
}

/// An access ACL with a named-user entry, in the kernel's layout: version 2,
/// then (tag, permissions, id) entries. The named user is this one, the one
/// uid every user namespace it runs in maps.
pub(super) fn acl() -> Vec<u8> {
    // SAFETY: geteuid has no preconditions.
    let user = unsafe { libc::geteuid() };
    let mut value = 2u32.to_le_bytes().to_vec();
    for (tag, perm, id) in [
        (0x01u16, 6u16, u32::MAX),
        (0x02, 4, user),
        (0x04, 4, u32::MAX),
        (0x10, 4, u32::MAX),
        (0x20, 0, u32::MAX),
    ] {
        value.extend(tag.to_le_bytes());
        value.extend(perm.to_le_bytes());
        value.extend(id.to_le_bytes());
    }
    value
}

#[test]
fn other_attributes_and_acls_refuse_with_and_without_a_label() {
    for (name, value) in [
        ("user.synthetic", b"kept".to_vec()),
        // A name the label's name is a prefix of is another attribute.
        ("user.rivet-test-label-2", b"kept".to_vec()),
        ("system.posix_acl_access", acl()),
    ] {
        for labelled in [false, true] {
            let (root, open) = stamped("label-beside");
            let path = root.join(WIDGETS);
            if let Err(e) = try_set(&path, name, &value) {
                assert_eq!(e.raw_os_error(), Some(libc::ENOTSUP), "{name}: {e}");
                eprintln!("{name} is unsupported on this filesystem");
                continue;
            }
            if labelled {
                set_label(&path, OWN);
            }
            let before = read(&root, WIDGETS);
            let inode = std::fs::metadata(&path).unwrap().ino();
            let held = guards(&root, &open);
            let (code, out) = finish(spawn(
                &root,
                "set",
                &set_item(&held[0].0, &held[0].1, "[x] Must not publish."),
                &[label_env()],
            ));
            assert_eq!(code, 2, "{name}, labelled={labelled}: {out}");
            assert_eq!(out["error"]["code"], "path_rejected", "{out}");
            assert!(
                out["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("extended attributes or ACLs are not preserved"),
                "{out}"
            );
            assert_untouched(&root, inode, &before, &held);
            assert_eq!(label(&path).as_deref(), labelled.then_some(OWN));
        }
    }
}

#[test]
fn a_move_keeps_each_files_own_label_and_undoes_the_pair_on_a_refusal() {
    let s = MoveStore::new("tight", false);
    set_label(&s.root.join(A), OWN);
    set_label(&s.root.join(B), OTHER);
    let before = [s.read(A), s.read(B)];
    let kept = |s: &MoveStore| {
        assert_eq!(label(&s.root.join(A)).as_deref(), Some(OWN));
        assert_eq!(label(&s.root.join(B)).as_deref(), Some(OTHER));
        assert!(temp_files(&s.root).is_empty());
    };
    // The destination is replaced first, so the second label is the source's.
    for fault in ["label_apply@1=EPERM", "label_apply@2=EPERM"] {
        let (code, out) = s.run(
            "move",
            s.request(),
            &[label_env(), ("RIVET_TEST_FAULT", fault.into())],
        );
        assert_eq!(code, 2, "{fault}: {out}");
        assert_eq!(out["error"]["code"], "path_rejected", "{fault}: {out}");
        assert_eq!([s.read(A), s.read(B)], before, "{fault}");
        assert!(s.records().is_empty(), "{fault}");
        kept(&s);
    }
    let (code, out) = s.run("move", s.request(), &[label_env()]);
    assert_eq!(code, 0, "{out}");
    assert_ne!([s.read(A), s.read(B)], before);
    kept(&s);
}

#[test]
fn new_files_take_the_directory_default_and_existing_archives_keep_their_own() {
    let s = archive_store("label-archive");
    let ids = s.items();
    let archive = s.root.join("archive/month/closed.md");
    set_label(&s.root.join(WIDGETS), OWN);
    set_label(&archive, OTHER);
    let (code, out) = s.run("archive-copy", archive_request(&s, &ids[1]), &[label_env()]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(label(&archive).as_deref(), Some(OTHER));
    assert_eq!(label(&s.root.join(WIDGETS)).as_deref(), Some(OWN));

    let (code, out) = s.run(
        "create",
        json!({"path": "tracking/new.md", "content": "# New\n"}),
        &[label_env()],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(label(&s.root.join("tracking/new.md")), None);
}

#[test]
fn labelled_bookkeeping_does_not_refuse_and_appends_keep_the_label() {
    let s = Store::new("label-bookkeeping", "refuse");
    let ids = s.items();
    let (code, out) = s.set(&ids[0], "[ ] **Ship.** Once.", &[label_env()]);
    assert_eq!(code, 0, "{out}");
    let rivet_dir = s.root.join(".rivet");
    for name in ["lock", "commits.jsonl", "seq", ".gitignore"] {
        set_label(&rivet_dir.join(name), OWN);
    }
    let receipts = read(&s.root, ".rivet/commits.jsonl");
    let (code, out) = s.set(&ids[0], "[ ] **Ship.** Twice.", &[label_env()]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out["commit"]["status"], "committed", "{out}");
    let grown = read(&s.root, ".rivet/commits.jsonl");
    assert!(grown.starts_with(&receipts) && grown.len() > receipts.len());
    for name in ["lock", "commits.jsonl"] {
        assert_eq!(label(&rivet_dir.join(name)).as_deref(), Some(OWN), "{name}");
    }
    // The counter is Rivet's own and is republished with the default.
    assert_eq!(label(&rivet_dir.join("seq")), None);

    // Re-running init appends a missing ignore line in place.
    let ignore = rivet_dir.join(".gitignore");
    std::fs::write(&ignore, "/lock\n").unwrap();
    let mut init = raw_command();
    let (key, value) = label_env();
    let out = init
        .arg("--root")
        .arg(&s.root)
        .arg("init")
        .env(key, value)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(read(&s.root, ".rivet/.gitignore").starts_with("/lock\n/seq\n"));
    assert_eq!(label(&ignore).as_deref(), Some(OWN));
}
