//! A replacement records the target's permission bits, group, extended
//! attributes and link and owner state before it stages, and checks them again
//! through the descriptor it re-reads the bytes through before the rename. A
//! change made while the write is prepared refuses it and is kept.
use super::label::{acl, assert_untouched, guards, label_env, try_set};
use super::*;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

fn chmod(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().mode() & 0o7777
}

/// Asserts a change is still there, given the metadata from before it.
type Kept = Box<dyn Fn(&Path, &std::fs::Metadata)>;

/// One outside change made while a write is paused before its rename.
struct Change {
    name: &'static str,
    /// Changes the file; `false` when the host cannot, with the reason printed.
    make: Box<dyn Fn(&Path) -> bool>,
    /// What the refusal's message names.
    named: &'static str,
    kept: Kept,
    /// Whether a retry is then refused at the start (`path_rejected`), as
    /// such a file always is, rather than applied.
    refused_at_start: bool,
}

fn changes() -> Vec<Change> {
    vec![
        Change {
            name: "permission bits",
            make: Box::new(|p| {
                chmod(p, 0o640);
                true
            }),
            named: "permission bits",
            kept: Box::new(|p, _| assert_eq!(mode(p), 0o640)),
            refused_at_start: false,
        },
        Change {
            name: "group",
            // Skipped, with the reason printed, without a second usable group.
            make: Box::new(|p| {
                other_group()
                    .filter(|other| *other != std::fs::metadata(p).unwrap().gid())
                    .is_some_and(|other| try_chgrp(p, other))
            }),
            named: "group",
            kept: Box::new(|p, was| assert_ne!(std::fs::metadata(p).unwrap().gid(), was.gid())),
            refused_at_start: false,
        },
        Change {
            name: "extended attribute",
            make: Box::new(|p| match try_set(p, "user.synthetic", b"kept") {
                Ok(()) => true,
                Err(e) if e.raw_os_error() == Some(libc::ENOTSUP) => {
                    eprintln!("skipped: user attributes are unsupported on this filesystem");
                    false
                }
                Err(e) => panic!("{e}"),
            }),
            named: "extended attributes or ACLs are not preserved",
            kept: Box::new(|p, _| {
                assert!(xattr_names(p).contains(&"user.synthetic".to_string()));
            }),
            refused_at_start: true,
        },
        Change {
            name: "ACL",
            make: Box::new(|p| match try_set(p, "system.posix_acl_access", &acl()) {
                Ok(()) => true,
                Err(e) if e.raw_os_error() == Some(libc::ENOTSUP) => {
                    eprintln!("skipped: ACLs are unsupported on this filesystem");
                    false
                }
                Err(e) => panic!("{e}"),
            }),
            named: "extended attributes or ACLs are not preserved",
            kept: Box::new(|p, _| {
                assert!(xattr_names(p).contains(&"system.posix_acl_access".to_string()));
            }),
            refused_at_start: true,
        },
        Change {
            name: "hard link",
            make: Box::new(|p| {
                std::fs::hard_link(p, p.with_extension("link")).unwrap();
                true
            }),
            named: "hard-linked files are not written",
            kept: Box::new(|p, _| assert_eq!(std::fs::metadata(p).unwrap().nlink(), 2)),
            refused_at_start: true,
        },
        Change {
            name: "setuid bit",
            make: Box::new(|p| {
                chmod(p, 0o4644);
                true
            }),
            named: "setuid, setgid or sticky bits are not preserved",
            kept: Box::new(|p, _| assert_eq!(mode(p), 0o4644)),
            refused_at_start: true,
        },
    ]
}

fn xattr_names(path: &Path) -> Vec<String> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    let mut names = vec![0u8; 64 * 1024];
    // SAFETY: a terminated path and a writable buffer of this length.
    let len = unsafe { libc::listxattr(path.as_ptr(), names.as_mut_ptr().cast(), names.len()) };
    names.truncate(usize::try_from(len).unwrap());
    names
        .split(|b| *b == 0)
        .filter(|n| !n.is_empty())
        .map(|n| String::from_utf8(n.to_vec()).unwrap())
        .collect()
}

#[test]
fn metadata_changed_while_a_write_is_prepared_refuses_and_is_kept() {
    for change in changes() {
        let (root, open) = stamped("metadata-changed");
        let path = root.join(WIDGETS);
        chmod(&path, 0o644);
        let before = read(&root, WIDGETS);
        let was = std::fs::metadata(&path).unwrap();
        let inode = was.ino();
        let held = guards(&root, &open);
        let pause = Pause::new(&root, "before_rename");
        let request = set_item(&held[0].0, &held[0].1, "[x] **Ship.** Later.");
        let writer = pause.wait_for(spawn(&root, "set", &request, &[pause.env(), label_env()]));
        if !(change.make)(&path) {
            pause.release();
            let (code, out) = finish(writer);
            assert_eq!(code, 0, "{}: {out}", change.name);
            continue;
        }
        pause.release();
        let (code, out) = finish(writer);
        let name = change.name;
        assert_eq!(code, 2, "{name}: {out}");
        assert_eq!(out["error"]["code"], "external_change", "{name}: {out}");
        let message = out["error"]["message"].as_str().unwrap();
        assert!(message.contains(change.named), "{name}: {out}");
        assert!(
            message.contains("changed outside Rivet while this write was prepared"),
            "{name}: {out}"
        );
        assert_untouched(&root, inode, &before, &held);
        (change.kept)(&path, &was);

        // A retry starts from the file as it is now.
        let (code, out) = finish(spawn(&root, "set", &request, &[label_env()]));
        if change.refused_at_start {
            assert_eq!(code, 2, "{name}: {out}");
            assert_eq!(out["error"]["code"], "path_rejected", "{name}: {out}");
            assert_untouched(&root, inode, &before, &held);
        } else {
            assert_eq!(code, 0, "{name}: {out}");
            assert!(read(&root, WIDGETS).contains("Later."), "{name}");
        }
        (change.kept)(&path, &was);
    }
}

/// Times move whatever a write does; they cannot change what it would carry.
#[test]
fn touched_times_and_a_ctime_change_alone_do_not_refuse() {
    for (name, touch) in [
        (
            "mtime and atime",
            Box::new(|p: &Path| {
                let file = std::fs::File::options().write(true).open(p).unwrap();
                let then = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1);
                file.set_times(
                    std::fs::FileTimes::new()
                        .set_accessed(then)
                        .set_modified(then),
                )
                .unwrap();
            }) as Box<dyn Fn(&Path)>,
        ),
        // The same mode again: only the change time moves.
        ("ctime", Box::new(|p: &Path| chmod(p, mode(p)))),
    ] {
        let (root, open) = stamped("metadata-times");
        let path = root.join(WIDGETS);
        let held = guards(&root, &open);
        let pause = Pause::new(&root, "before_rename");
        let request = set_item(&held[0].0, &held[0].1, "[x] **Ship.** Later.");
        let writer = pause.wait_for(spawn(&root, "set", &request, &[pause.env(), label_env()]));
        touch(&path);
        pause.release();
        let (code, out) = finish(writer);
        assert_eq!(code, 0, "{name}: {out}");
        assert_eq!(out["status"], "applied", "{name}: {out}");
        assert!(read(&root, WIDGETS).contains("Later."), "{name}");
        assert!(temp_files(&root).is_empty(), "{name}");
    }
}

/// A target made unreadable fails the re-read itself: that failure refuses,
/// with nothing written. A process that can still read it sees the new mode.
#[test]
fn a_target_made_unreadable_while_a_write_is_prepared_refuses() {
    let (root, open) = stamped("metadata-unreadable");
    let path = root.join(WIDGETS);
    chmod(&path, 0o644);
    let before = read(&root, WIDGETS);
    let inode = std::fs::metadata(&path).unwrap().ino();
    let held = guards(&root, &open);
    let pause = Pause::new(&root, "before_rename");
    let request = set_item(&held[0].0, &held[0].1, "[x] **Ship.** Later.");
    let writer = pause.wait_for(spawn(&root, "set", &request, &[pause.env(), label_env()]));
    chmod(&path, 0o000);
    // Privilege, such as root in a user namespace, opens it anyway.
    let readable = std::fs::File::open(&path).is_ok();
    pause.release();
    let (code, out) = finish(writer);
    assert_eq!(code, 2, "{out}");
    let expected = if readable { "external_change" } else { "io" };
    assert_eq!(out["error"]["code"], expected, "{out}");
    assert_eq!(mode(&path), 0o000);
    chmod(&path, 0o644);
    assert_untouched(&root, inode, &before, &held);
}
