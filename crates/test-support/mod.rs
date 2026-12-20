//! Fixtures shared by core unit/integration tests and CLI tests.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

mod cleanup;

/// Prepare fixture Git with the production KEEP_ENV allowlist and an isolated home.
/// Return the command so tests can also inspect failures or hold a child open.
#[allow(dead_code)] // This module is compiled separately into each test binary.
pub fn git(dir: &Path, home: &Path, args: &[&str]) -> std::process::Command {
    let mut cmd = std::process::Command::new("git");
    // As production pins for its own calls (markrivet_core::git): a fixture commit must
    // not leave a detached auto-maintenance writing `.git` (git 2.56 holds
    // `objects/maintenance.lock`) while a later read-only assertion snapshots it.
    cmd.args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
        .args(args)
        .current_dir(dir)
        .env_clear();
    // Keep in sync with markrivet_core::git::KEEP_ENV.
    for key in ["PATH", "HOME", "XDG_CONFIG_HOME", "LANG", "LC_ALL", "TZ"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.env("HOME", home)
        .env("XDG_CONFIG_HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1");
    cmd
}

/// Independent birth-time oracle using BSD stat, including nanoseconds.
#[cfg(target_os = "macos")]
#[allow(dead_code)] // This module is compiled separately into each test binary.
pub fn birth_time_ns(path: &Path) -> u64 {
    let out = std::process::Command::new("/usr/bin/stat")
        .args(["-f", "%.9FB", "--"])
        .arg(path)
        .output()
        .expect("BSD stat for the fence birth-time assertion");
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    let (seconds, nanos) = text.trim().split_once('.').expect("birth-time nanoseconds");
    assert_eq!(nanos.len(), 9, "{text}");
    seconds.parse::<u64>().unwrap() * 1_000_000_000 + nanos.parse::<u64>().unwrap()
}

/// Independent birth-time oracle using GNU stat, including nanoseconds.
#[cfg(not(target_os = "macos"))]
#[allow(dead_code)] // This module is compiled separately into each test binary.
pub fn birth_time_ns(path: &Path) -> u64 {
    let out = std::process::Command::new("stat")
        .args(["--printf=%W %w", "--"])
        .arg(path)
        .env("LC_ALL", "C")
        .output()
        .expect("GNU stat for the fence birth-time assertion");
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    let (seconds, date) = text.split_once(' ').unwrap();
    let fraction = date.split_once('.').expect("birth-time nanoseconds").1;
    let nanos = fraction.split_whitespace().next().unwrap();
    assert_eq!(nanos.len(), 9, "{text}");
    seconds.parse::<u64>().unwrap() * 1_000_000_000 + nanos.parse::<u64>().unwrap()
}

/// Reserve a fixture and its sidecars until the allocating test thread exits.
/// The container owns sibling homes, pause handshakes and renamed roots too.
pub fn scratch(name: &str) -> PathBuf {
    let parent = option_env!("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let owner = cleanup::Owner::reserve(&parent, name);
    let root = owner.path().join("fixture");
    std::fs::create_dir(&root).unwrap();
    cleanup::register(owner);
    root
}

/// Reserve within an already owned parent (also used to test collisions).
pub fn scratch_in(parent: &Path, name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    std::fs::create_dir_all(parent).unwrap();
    // /proc resolves symlinks in cwd, executables and descriptors. Own the
    // same physical path even when the Cargo target directory uses an alias.
    let parent = std::fs::canonicalize(parent).unwrap();
    // PIDs and local counters can repeat in sandbox namespaces and separate
    // test binaries. Only create_dir's exclusive reservation proves ownership.
    loop {
        let dir = parent.join(format!(
            "{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match std::fs::create_dir(&dir) {
            Ok(()) => return dir,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => panic!("cannot allocate synthetic fixture: {e}"),
        }
    }
}
