//! Keeps one checkout's tests from failing another's on the same machine.
//!
//! The engine's lock scan inspects every process there is, and one it cannot
//! judge keeps every git lock: one whose main thread has exited while other
//! threads run, or a git it cannot place. The test that makes such processes, `lock_veto_threads.rs`, therefore runs alone
//! machine-wide ([`alone`]), and a test whose engine scans while it clears a
//! lock says so first ([`shared`]). Tests that share run side by side.
//!
//! The lock is advisory and on a fixed path: `TMPDIR` can differ between two
//! checkouts' runs, and the scan sees both.
#![allow(dead_code)] // This module is compiled separately into each test binary.

use std::cell::OnceCell;
use std::fs::File;

const PATH: &str = "/tmp/markrivet-tests.scan-lock";

thread_local! {
    static SHARE: OnceCell<File> = const { OnceCell::new() };
}

/// Read-only is enough to lock it, and the only way to open another user's file
/// here. Whoever makes it leaves it readable to all, whatever their umask.
fn open() -> File {
    use std::os::unix::fs::PermissionsExt;
    File::open(PATH)
        .or_else(|_| {
            if let Ok(made) = File::options().write(true).create_new(true).open(PATH) {
                made.set_permissions(std::fs::Permissions::from_mode(0o644))?;
            }
            File::open(PATH)
        })
        .unwrap_or_else(|e| panic!("{PATH}: {e}"))
}

/// Until this test's thread ends, no process made by [`alone`]'s holder is
/// running. Call it before the test starts a process or a clock, since it can
/// wait for a whole run of that test. Only Linux has the case.
pub fn shared() {
    if cfg!(target_os = "linux") {
        SHARE.with(|share| {
            share.get_or_init(|| {
                let file = open();
                file.lock_shared().unwrap();
                file
            });
        });
    }
}

/// No test that called [`shared`], and no other holder, is running until every
/// copy of the returned file is closed. Give each process made a copy, so that
/// one left behind by a killed test still holds the others off.
pub fn alone() -> File {
    let file = open();
    file.lock().unwrap();
    file
}
