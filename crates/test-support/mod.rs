//! Fixtures shared by core unit/integration tests and CLI tests.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

mod cleanup;
// Probe commands can be unavailable; their refusal policy is shared on every host.
pub mod namespace;
pub mod process;
pub mod scan;

/// Whether the fixture filesystem stores a file name that is not UTF-8.
/// APFS, the macOS default, refuses one (`EILSEQ`), so a fixture that needs
/// one on disk runs on Linux only. Git's index holds any bytes on both; see
/// [`stage_native`].
#[allow(dead_code)] // This module is compiled separately into each test binary.
pub const NON_UTF8_NAMES: bool = cfg!(target_os = "linux");

/// Stage `content` at the native path `name` in the index only, leaving the
/// working tree alone, as a file added and then deleted from disk would be.
/// A repository can carry a name that is not UTF-8 even where the
/// filesystem refuses one.
#[allow(dead_code)] // This module is compiled separately into each test binary.
pub fn stage_native(dir: &Path, home: &Path, name: &[u8], content: &[u8]) {
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    let mut hash = git(dir, home, &["hash-object", "-w", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    hash.stdin.take().unwrap().write_all(content).unwrap();
    let out = hash.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let blob = String::from_utf8(out.stdout).unwrap();
    let out = git(
        dir,
        home,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "100644",
            blob.trim(),
        ],
    )
    .arg(std::ffi::OsStr::from_bytes(name))
    .output()
    .unwrap();
    assert!(out.status.success(), "{out:?}");
}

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

/// A directory nobody but root may search until this is dropped.
#[allow(dead_code)] // This module is compiled separately into each test binary.
pub struct Shut(pub PathBuf);

#[allow(dead_code)]
impl Shut {
    pub fn new(dir: PathBuf) -> Shut {
        let shut = Shut(dir);
        shut.mode(0);
        shut
    }

    fn mode(&self, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(mode)).unwrap();
    }
}

impl Drop for Shut {
    fn drop(&mut self) {
        self.mode(0o755);
    }
}

/// A deterministic generator for generated cases: xorshift64*, seeded per case
/// with an odd number.
#[allow(dead_code)] // This module is compiled separately into each test binary.
pub struct Rng(pub u64);

#[allow(dead_code)]
impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}
