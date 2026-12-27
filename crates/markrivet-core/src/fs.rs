//! Project root, path confinement, the writer lock and durable replacement.
//!
//! Cooperating Rivet writers serialise on one advisory lock file that is
//! never unlinked, so its identity survives every target replacement. The
//! guarantee covers Rivet writers on a local Linux filesystem; an editor that
//! ignores the lock can still race the final rename. A live Emacs lock
//! beside the target refuses the write ([`crate::editor_lock`]).
//!
//! Every document access walks from the project root with `O_NOFOLLOW`
//! directory descriptors and then works relative to the parent descriptor, so
//! swapping a path component for a symlink after the check cannot redirect a
//! read, the temporary file or the rename.
use crate::contract::SyntaxCause;
use crate::platform;
use crate::{Diagnostic, ErrorCode};
use std::ffi::{CStr, CString};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
pub const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(10);

/// The ignored directory under `.rivet/` that holds pending records and
/// stages every other bookkeeping file's replacement.
pub const STAGING: &str = "pending";

/// The largest whole log read or complete line in a backwards log scan.
pub const MAX_LOG_BYTES: u64 = 256 * 1024 * 1024;

/// Debug tests lower the read bound without creating a 256 MiB fixture.
pub(crate) fn log_read_limit() -> u64 {
    #[cfg(debug_assertions)]
    if let Some(limit) = std::env::var("RIVET_TEST_LOG_BYTES")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|n| *n > 0 && *n < MAX_LOG_BYTES)
    {
        return limit;
    }
    MAX_LOG_BYTES
}

const LOG_CHUNK_BYTES: usize = 64 * 1024;

/// Why a log append did not complete.
#[derive(Debug, Clone)]
pub enum LogFailure {
    /// The line may be partly written; the next append truncates it.
    Append(Diagnostic),
    /// The whole line is written but its sync failed.
    Sync(Diagnostic),
}

impl LogFailure {
    pub fn diagnostic(&self) -> &Diagnostic {
        match self {
            LogFailure::Append(d) | LogFailure::Sync(d) => d,
        }
    }
}

fn store_shown(sub: Option<&str>, name: &str) -> String {
    match sub {
        Some(sub) => format!(".rivet/{sub}/{name}"),
        None => format!(".rivet/{name}"),
    }
}

/// Lines `.rivet/.gitignore` carries: the lock and commit-mode bookkeeping
/// that must never be committed. Only the engine's own files: a tool that keeps
/// others in `.rivet/` adds its own lines, which `init` leaves alone.
pub const RIVET_IGNORES: [&str; 4] = ["/lock", "/seq", "/pending/", "/commits.jsonl"];

/// The one spelling of a request path: `/`-separated components with empty
/// and `.` components dropped. `..` and absolute paths are refused. Bindings,
/// git lookups and reports only ever see this form, so `tracking//a.md` and
/// `tracking/./a.md` are the same document as `tracking/a.md`.
pub fn canonical_path(rel: &str) -> Result<String, Diagnostic> {
    let reject = |why: &str| Diagnostic::new(ErrorCode::PathRejected, format!("{rel:?}: {why}"));
    if rel.starts_with('/') {
        return Err(reject("paths are relative to the project root"));
    }
    let parts: Vec<&str> = rel
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    if parts.contains(&"..") {
        return Err(reject("only plain path components are allowed"));
    }
    if parts.is_empty() {
        return Err(reject("paths are relative to the project root"));
    }
    Ok(parts.join("/"))
}

/// The supported document extensions, shared by target validation and readers.
pub(crate) fn is_document_path(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|extension| extension.to_str()),
        Some("md" | "markdown")
    )
}

/// Set once a rename has been attempted in this process. A crash handler
/// uses it to report a possibly-applied write instead of a safe refusal.
pub static COMMIT_STARTED: AtomicBool = AtomicBool::new(false);

/// A project root held open by descriptor for its lifetime, so renaming or
/// replacing the root path mid-write cannot redirect any access.
#[derive(Debug, Clone)]
pub struct Project {
    pub root: PathBuf,
    fd: Arc<OwnedFd>,
}

/// Held for the whole read-verify-replace sequence; dropping releases it.
pub struct WriterLock {
    _file: File,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Commit {
    Applied,
    /// The rename happened but the directory sync failed: the new bytes are
    /// visible and may not be durable. Never retry blindly.
    AppliedNotDurable,
}

/// A confined document: its parent directory descriptor and final name.
struct Located {
    dir: OwnedFd,
    name: CString,
}

fn io(code: ErrorCode, what: &str, e: std::io::Error) -> Diagnostic {
    Diagnostic::new(code, format!("{what}: {e}"))
}

fn check(ret: libc::c_int) -> std::io::Result<libc::c_int> {
    if ret < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

/// Rename without replacing an existing destination, retaining the kernel's errno.
/// On Linux use the syscall directly: Rust's bundled musl has no `renameat2` wrapper.
/// Unsupported kernels or filesystems must fail rather than use a weaker rename.
pub(crate) fn rename_noreplace(
    old_dir: RawFd,
    old_name: &CStr,
    new_dir: RawFd,
    new_name: &CStr,
) -> std::io::Result<()> {
    // SAFETY: both pathnames are NUL-terminated and live through the call.
    // Invalid descriptors or paths are rejected by the kernel.
    #[cfg(target_os = "linux")]
    let ret = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            old_dir,
            old_name.as_ptr(),
            new_dir,
            new_name.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(target_os = "macos")]
    // SAFETY: as above.
    let ret = unsafe {
        libc::renameatx_np(
            old_dir,
            old_name.as_ptr(),
            new_dir,
            new_name.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    if ret == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

// Linux UAPI bit, also needed on musl where the pinned libc omits it.
#[cfg(target_os = "linux")]
const STATX_BTIME: u32 = 0x0800;

// Linux's fixed 256-byte statx ABI, retaining only the birth-time fields.
// libc exposes its statx struct only on GNU targets, so this layout is shared
// by GNU and musl. The opaque regions include every other field and reserve.
#[cfg(target_os = "linux")]
#[repr(C)]
struct BirthStat {
    mask: u32,
    before_birth: [u8; 76],
    seconds: i64,
    nanoseconds: u32,
    after_birth: [u8; 164],
}

#[cfg(target_os = "linux")]
const _: () = {
    assert!(std::mem::size_of::<BirthStat>() == 256);
    assert!(std::mem::offset_of!(BirthStat, seconds) == 80);
    assert!(std::mem::offset_of!(BirthStat, nanoseconds) == 88);
};

#[cfg(target_os = "linux")]
impl BirthStat {
    fn nanos(&self) -> std::io::Result<u64> {
        let unsupported = || {
            std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "filesystem birth time is unavailable or outside the fence timestamp range",
            )
        };
        if self.mask & STATX_BTIME == 0 || self.nanoseconds >= 1_000_000_000 {
            return Err(unsupported());
        }
        u64::try_from(self.seconds)
            .ok()
            .and_then(|seconds| seconds.checked_mul(1_000_000_000))
            .and_then(|nanos| nanos.checked_add(u64::from(self.nanoseconds)))
            .ok_or_else(unsupported)
    }
}

/// Birth time of the held inode, including an unlinked file, without pathname lookup.
/// Missing or unrepresentable birth time is unsupported; never substitute another clock.
#[cfg(target_os = "linux")]
pub(crate) fn birth_time_ns(fd: RawFd) -> std::io::Result<u64> {
    fault_errno("statx_birth")?;
    // SAFETY: every field is an integer or byte array, for which all-zero is valid.
    let mut stat: BirthStat = unsafe { std::mem::zeroed() };
    // SAFETY: the empty pathname is terminated; stat is an aligned, writable
    // 256-byte kernel statx buffer. AT_EMPTY_PATH selects the held descriptor.
    let ret = unsafe {
        libc::syscall(
            libc::SYS_statx,
            fd,
            c"".as_ptr(),
            libc::AT_EMPTY_PATH,
            STATX_BTIME,
            &mut stat as *mut BirthStat,
        )
    };
    if ret != 0 {
        return Err(std::io::Error::last_os_error());
    }
    stat.nanos()
}

/// Birth time of the held inode, including an unlinked file, without pathname lookup.
/// Missing or unrepresentable birth time is unsupported; never substitute another clock.
#[cfg(target_os = "macos")]
pub(crate) fn birth_time_ns(fd: RawFd) -> std::io::Result<u64> {
    fault_errno("statx_birth")?;
    // SAFETY: a zeroed stat is a valid out-parameter.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: an owned out-parameter; fstat rejects an invalid descriptor.
    check(unsafe { libc::fstat(fd, &mut st) })?;
    // A volume that records no birth time reports zero, or minus one.
    match (
        u64::try_from(st.st_birthtime),
        u64::try_from(st.st_birthtime_nsec),
    ) {
        (Ok(seconds @ 1..), Ok(nanos @ 0..1_000_000_000)) => seconds
            .checked_mul(1_000_000_000)
            .and_then(|total| total.checked_add(nanos)),
        _ => None,
    }
    .ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "filesystem birth time is unavailable or outside the fence timestamp range",
        )
    })
}

pub(crate) fn open_at(
    dir: RawFd,
    name: &CStr,
    flags: libc::c_int,
    mode: libc::c_uint,
) -> std::io::Result<OwnedFd> {
    // SAFETY: `name` is NUL-terminated; the returned descriptor is owned here.
    let fd = check(unsafe { libc::openat(dir, name.as_ptr(), flags | libc::O_CLOEXEC, mode) })?;
    // SAFETY: openat returned a fresh descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn stat_at(dir: RawFd, name: &CStr) -> std::io::Result<libc::stat> {
    // SAFETY: a zeroed stat is a valid out-parameter.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: valid descriptor, NUL-terminated name, owned out-parameter.
    check(unsafe { libc::fstatat(dir, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) })?;
    Ok(st)
}

/// Open one directory component without following a symlink.
fn open_dir_at(dir: RawFd, name: &CStr) -> std::io::Result<File> {
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW;
    open_at(dir, name, flags, 0).map(File::from)
}

/// Make one private directory; an existing name is an error.
fn make_dir_at(dir: RawFd, name: &CStr) -> std::io::Result<()> {
    // SAFETY: held directory descriptor and a NUL-terminated component.
    check(unsafe { libc::mkdirat(dir, name.as_ptr(), 0o700) }).map(drop)
}

/// [`make_dir_at`], accepting a name that is already there.
fn ensure_dir_at(dir: RawFd, name: &CStr) -> std::io::Result<()> {
    match make_dir_at(dir, name) {
        Err(e) if e.raw_os_error() != Some(libc::EEXIST) => Err(e),
        _ => Ok(()),
    }
}

fn stat_held(file: &File) -> std::io::Result<libc::stat> {
    // SAFETY: a zeroed stat is a valid out-parameter.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: a held descriptor and an owned out-parameter.
    check(unsafe { libc::fstat(file.as_raw_fd(), &mut st) })?;
    Ok(st)
}

/// Whether two results name one file. Enough while either is held open: a
/// closed file's inode number can be given to a new one.
fn same_inode(a: &libc::stat, b: &libc::stat) -> bool {
    (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino)
}

/// [`same_inode`] for a file that was not held open in between: one that took
/// over its inode number changed later.
fn same_unheld_file(a: &libc::stat, b: &libc::stat) -> bool {
    same_inode(a, b) && (a.st_ctime, a.st_ctime_nsec) == (b.st_ctime, b.st_ctime_nsec)
}

/// Remove `name` if `own` accepts what it holds; a missing name is fine. What
/// takes the name after that check is removed unseen.
/// `flags` is 0, or `AT_REMOVEDIR` for a directory, which must be empty.
fn remove_own(
    dir: RawFd,
    name: &CStr,
    own: impl FnOnce(&libc::stat) -> bool,
    flags: libc::c_int,
) -> std::io::Result<()> {
    let st = match stat_at(dir, name) {
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(()),
        found => found?,
    };
    if !own(&st) {
        return Err(std::io::Error::other(format!(
            "{} was replaced",
            name.to_string_lossy()
        )));
    }
    // SAFETY: held directory descriptor and a NUL-terminated name.
    check(unsafe { libc::unlinkat(dir, name.as_ptr(), flags) }).map(drop)
}

fn is_kind(st: &libc::stat, kind: libc::mode_t) -> bool {
    st.st_mode & libc::S_IFMT == kind
}

fn open_root(root: &Path) -> Result<Project, Diagnostic> {
    let path = CString::new(root.as_os_str().as_bytes())
        .map_err(|_| Diagnostic::new(ErrorCode::PathRejected, "project root contains NUL"))?;
    let fd = open_at(libc::AT_FDCWD, &path, libc::O_RDONLY | libc::O_DIRECTORY, 0)
        .map_err(|e| io(ErrorCode::NotFound, "project root", e))?;
    let rivet = CString::new(".rivet").expect("static");
    match stat_at(fd.as_raw_fd(), &rivet) {
        Ok(st) if is_kind(&st, libc::S_IFDIR) => Ok(Project {
            root: root.to_path_buf(),
            fd: Arc::new(fd),
        }),
        _ => Err(Diagnostic::new(
            ErrorCode::NotFound,
            format!(
                "{} has no .rivet directory; run `markrivet init`",
                root.display()
            ),
        )),
    }
}

/// The [`RIVET_IGNORES`] lines `.rivet/.gitignore` text lacks, compared line
/// by line as git reads a pattern.
pub fn missing_ignores(text: &str) -> Vec<&'static str> {
    RIVET_IGNORES
        .into_iter()
        // Git keeps leading whitespace in a pattern and drops trailing spaces.
        .filter(|want| {
            !text
                .lines()
                .any(|l| l.trim_end_matches('\r').trim_end_matches(' ') == *want)
        })
        .collect()
}

impl Project {
    /// The held root descriptor, for children that must start in the project
    /// this process opened rather than whatever the root path names now.
    pub(crate) fn root_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    /// The nearest ancestor of `start` holding a `.rivet` directory.
    pub fn discover(start: &Path) -> Result<Project, Diagnostic> {
        let start =
            fs::canonicalize(start).map_err(|e| io(ErrorCode::NotFound, "project start", e))?;
        for dir in start.ancestors() {
            if fs::symlink_metadata(dir.join(".rivet")).is_ok_and(|m| m.is_dir()) {
                return open_root(dir);
            }
        }
        Err(Diagnostic::new(
            ErrorCode::NotFound,
            "no .rivet directory here or above; run `markrivet init` or pass --root",
        ))
    }

    /// The project at `root` itself, which must hold a `.rivet` directory.
    pub fn open(root: &Path) -> Result<Project, Diagnostic> {
        let root =
            fs::canonicalize(root).map_err(|e| io(ErrorCode::NotFound, "project root", e))?;
        open_root(&root)
    }

    /// Create `.rivet/` with its schema directory and an ignore file for the
    /// lock and commit bookkeeping. Re-run on a project, it appends any
    /// missing ignore line and leaves the rest of the file as it was.
    pub fn init(root: &Path) -> Result<Project, Diagnostic> {
        let root =
            fs::canonicalize(root).map_err(|e| io(ErrorCode::NotFound, "project root", e))?;
        let dir = root.join(".rivet");
        if fs::symlink_metadata(&dir).is_ok_and(|m| !m.is_dir()) {
            return Err(Diagnostic::new(
                ErrorCode::PathRejected,
                ".rivet exists and is not a directory",
            ));
        }
        fs::create_dir_all(dir.join("schemas"))
            .map_err(|e| io(ErrorCode::Io, "create .rivet", e))?;
        let project = open_root(&root)?;
        // Under the project lock, and append-only: the existing bytes,
        // permissions and attributes are never rewritten, so a crash leaves
        // at worst a partial last line after them.
        let lock = project.lock(DEFAULT_LOCK_TIMEOUT)?;
        let current = project.read_config(&[".gitignore"])?.unwrap_or_default();
        let missing = missing_ignores(&String::from_utf8_lossy(&current));
        if !missing.is_empty() {
            let mut tail = String::new();
            if current.last().is_some_and(|b| *b != b'\n') {
                tail.push('\n');
            }
            for line in missing {
                tail.push_str(line);
                tail.push('\n');
            }
            project.append_config(&lock, ".gitignore", tail.as_bytes())?;
        }
        drop(lock);
        Ok(project)
    }
}

/// Reads, locks and writes below the request contract: not part of the library's
/// supported surface.
#[doc(hidden)]
impl Project {
    /// Append to `.rivet/<name>`, creating it if absent, relative to the held
    /// root without symlinks, then sync. A failure after the write is
    /// `commit_uncertain`: the bytes may be there.
    fn append_config(
        &self,
        _lock: &WriterLock,
        name: &str,
        bytes: &[u8],
    ) -> Result<(), Diagnostic> {
        let shown = format!(".rivet/{name}");
        let fail = |e: std::io::Error| io(ErrorCode::Io, &shown, e);
        let rivet = open_at(
            self.fd.as_raw_fd(),
            &CString::new(".rivet").expect("static"),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
            0,
        )
        .map_err(fail)?;
        let mut file = File::from(
            open_at(
                rivet.as_raw_fd(),
                &CString::new(name).expect("static name"),
                libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_NOFOLLOW,
                0o644,
            )
            .map_err(fail)?,
        );
        if !file.metadata().map_err(fail)?.is_file() {
            return Err(Diagnostic::new(
                ErrorCode::PathRejected,
                format!("{shown}: not a regular file"),
            ));
        }
        // The document rules: a write must not reach another link, change
        // ownership, or lose special bits or attributes the kernel clears.
        check_metadata(&file, &shown)?;
        file.write_all(bytes)
            .and_then(|()| fault("config_sync"))
            .and_then(|()| file.sync_all())
            .and_then(|()| platform::sync_dir(rivet.as_raw_fd()))
            .map_err(|e| {
                io(
                    ErrorCode::CommitUncertain,
                    &format!("{shown} may have been appended to; re-read it"),
                    e,
                )
            })
    }

    /// Open `.rivet/<parts...>` from the root descriptor without following
    /// symlinks. `None` when the file does not exist.
    pub fn read_config(&self, parts: &[&str]) -> Result<Option<Vec<u8>>, Diagnostic> {
        let shown = format!(".rivet/{}", parts.join("/"));
        let fail = |e: std::io::Error| match e.raw_os_error() {
            Some(libc::ELOOP | libc::ENOTDIR) => Diagnostic::new(
                ErrorCode::PathRejected,
                format!("{shown}: symlinks are not followed"),
            ),
            _ => io(ErrorCode::Io, &shown, e),
        };
        let mut dir = open_at(
            self.fd.as_raw_fd(),
            &CString::new(".rivet").expect("static"),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
            0,
        )
        .map_err(fail)?;
        let (name, dirs) = parts.split_last().expect("a config path");
        for part in dirs {
            let part = CString::new(*part).expect("static path");
            dir = open_at(
                dir.as_raw_fd(),
                &part,
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
                0,
            )
            .map_err(fail)?;
        }
        let name = CString::new(*name).map_err(|_| {
            Diagnostic::new(ErrorCode::PathRejected, format!("{shown}: contains NUL"))
        })?;
        match open_read(dir.as_raw_fd(), &name) {
            Ok(file) => {
                let (bytes, _) = read_regular(file, MAX_FILE_BYTES).map_err(|e| match e {
                    ReadFailure::Io(e) => fail(e),
                    e => e.diagnostic(
                        &shown,
                        format!("{shown}: not a regular file"),
                        format!("{shown} is larger than {MAX_FILE_BYTES} bytes"),
                    ),
                })?;
                Ok(Some(bytes))
            }
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => Ok(None),
            Err(e) => Err(fail(e)),
        }
    }

    /// `.rivet/` itself, or `.rivet/<sub>` when `sub` is given, opened from
    /// the root descriptor without following symlinks. With `create`, a
    /// missing `sub` is made and `.rivet/` synced so the new entry is durable.
    fn store_dir(&self, sub: Option<&str>, create: bool) -> std::io::Result<Option<OwnedFd>> {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW;
        let rivet = open_at(
            self.fd.as_raw_fd(),
            &CString::new(".rivet").expect("static"),
            flags,
            0,
        )?;
        let Some(sub) = sub else {
            return Ok(Some(rivet));
        };
        let name = CString::new(sub).map_err(std::io::Error::other)?;
        match open_at(rivet.as_raw_fd(), &name, flags, 0) {
            Ok(fd) => Ok(Some(fd)),
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) && create => {
                // SAFETY: held directory descriptor and a NUL-terminated name.
                let made = unsafe { libc::mkdirat(rivet.as_raw_fd(), name.as_ptr(), 0o755) };
                if made != 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EEXIST)
                {
                    return Err(std::io::Error::last_os_error());
                }
                platform::sync_dir(rivet.as_raw_fd())?;
                open_at(rivet.as_raw_fd(), &name, flags, 0).map(Some)
            }
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Publish `.rivet/<sub>/<name>` (or `.rivet/<name>`) whole: a temporary
    /// file, synced, renamed over the name, then the directory synced. A
    /// reader sees the old bytes or the new ones, never a mixture.
    pub fn store_put(
        &self,
        _lock: &WriterLock,
        sub: Option<&str>,
        name: &str,
        bytes: &[u8],
    ) -> Result<(), Diagnostic> {
        let shown = store_shown(sub, name);
        let fail = |e: std::io::Error| io(ErrorCode::Io, &shown, e);
        let dir = self.store_dir(sub, true).map_err(fail)?.expect("created");
        // A file directly under `.rivet/` is staged in the ignored staging
        // directory, so a crash never leaves a temporary file git would see.
        let stage = match sub {
            Some(_) => None,
            None => Some(
                self.store_dir(Some(STAGING), true)
                    .map_err(fail)?
                    .expect("created"),
            ),
        };
        let from = stage.as_ref().unwrap_or(&dir).as_raw_fd();
        let target = CString::new(name).map_err(|e| fail(std::io::Error::other(e)))?;
        let temp = temp_name(&target);
        let written = (|| {
            let mut file = File::from(open_at(
                from,
                &temp,
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW,
                0o644,
            )?);
            file.write_all(bytes)?;
            file.sync_all()?;
            // SAFETY: both names are NUL-terminated, each relative to a held
            // directory descriptor on one filesystem.
            check(unsafe {
                libc::renameat(from, temp.as_ptr(), dir.as_raw_fd(), target.as_ptr())
            })?;
            platform::sync_dir(dir.as_raw_fd())
        })();
        if let Err(e) = written {
            // SAFETY: held descriptor and NUL-terminated name.
            unsafe { libc::unlinkat(from, temp.as_ptr(), 0) };
            return Err(fail(e));
        }
        Ok(())
    }

    /// Remove `.rivet/<sub>/<name>` for each name (a missing one is fine),
    /// then sync the directory.
    pub fn store_remove(
        &self,
        _lock: &WriterLock,
        sub: &str,
        names: &[&str],
    ) -> Result<(), Diagnostic> {
        let shown = store_shown(Some(sub), "");
        let fail = |e: std::io::Error| io(ErrorCode::Io, &shown, e);
        let Some(dir) = self.store_dir(Some(sub), false).map_err(fail)? else {
            return Ok(());
        };
        for name in names {
            let name = CString::new(*name).map_err(|e| fail(std::io::Error::other(e)))?;
            // SAFETY: held directory descriptor and NUL-terminated name.
            if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) } != 0
                && std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT)
            {
                return Err(fail(std::io::Error::last_os_error()));
            }
        }
        platform::sync_dir(dir.as_raw_fd()).map_err(fail)
    }

    pub fn store_list(
        &self,
        sub: &str,
        suffix: &str,
    ) -> Result<Vec<(String, Vec<u8>)>, Diagnostic> {
        self.store_list_bounded(sub, suffix, MAX_FILE_BYTES)
    }

    /// Every regular file in `.rivet/<sub>` whose name ends in `suffix`, with
    /// its bytes, sorted by name. Empty when the directory does not exist.
    pub(crate) fn store_list_bounded(
        &self,
        sub: &str,
        suffix: &str,
        max_bytes: u64,
    ) -> Result<Vec<(String, Vec<u8>)>, Diagnostic> {
        self.store_list_bounded_checked(sub, suffix, max_bytes, false)
    }

    pub(crate) fn store_list_bounded_strict(
        &self,
        sub: &str,
        suffix: &str,
        max_bytes: u64,
    ) -> Result<Vec<(String, Vec<u8>)>, Diagnostic> {
        self.store_list_bounded_checked(sub, suffix, max_bytes, true)
    }

    fn store_list_bounded_checked(
        &self,
        sub: &str,
        suffix: &str,
        max_bytes: u64,
        strict: bool,
    ) -> Result<Vec<(String, Vec<u8>)>, Diagnostic> {
        let shown = store_shown(Some(sub), "");
        let fail = |e: std::io::Error| io(ErrorCode::Io, &shown, e);
        let Some(dir) = self.store_dir(Some(sub), false).map_err(fail)? else {
            return Ok(vec![]);
        };
        let mut out = vec![];
        for entry in platform::read_dir(dir.as_raw_fd()).map_err(fail)? {
            let entry = entry.map_err(fail)?;
            let native = entry.file_name();
            if strict
                && native.as_bytes().ends_with(suffix.as_bytes())
                && (native.as_bytes().starts_with(b".") || native.to_str().is_none())
            {
                return Err(fail(std::io::Error::other(
                    "a hidden or non-UTF-8 bookkeeping name makes ownership unknown",
                )));
            }
            let name = native.to_string_lossy().into_owned();
            if name.starts_with('.') || !name.ends_with(suffix) {
                continue;
            }
            let cname =
                CString::new(name.as_bytes()).map_err(|e| fail(std::io::Error::other(e)))?;
            let file = match open_read(dir.as_raw_fd(), &cname) {
                Ok(file) => file,
                // Removed by its writer between the listing and the open.
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => continue,
                Err(e) => return Err(fail(e)),
            };
            let (bytes, _) = match read_regular(file, max_bytes) {
                Ok(capture) => capture,
                Err(ReadFailure::NotRegular) if !strict => continue,
                Err(e) => {
                    return Err(e.diagnostic(
                        &shown,
                        format!("{shown}{name}: not a regular file"),
                        format!("{shown}{name} exceeds the {max_bytes}-byte bookkeeping limit"),
                    ));
                }
            };
            out.push((name, bytes));
        }
        out.sort();
        Ok(out)
    }

    /// The next number from `.rivet/seq`, which only ever grows. Call it
    /// holding the writer lock.
    pub fn next_seq(&self, lock: &WriterLock) -> Result<u64, Diagnostic> {
        let current = match self.read_config(&["seq"])? {
            Some(bytes) => String::from_utf8_lossy(&bytes)
                .trim()
                .parse::<u64>()
                .map_err(|_| Diagnostic::new(ErrorCode::Io, ".rivet/seq is not a number"))?,
            None => 0,
        };
        let next = current + 1;
        self.store_put(lock, None, "seq", format!("{next}\n").as_bytes())?;
        Ok(next)
    }

    /// Append one whole line to the log `.rivet/<name>` and sync it. A last
    /// line left without its newline by an earlier failure is truncated
    /// first, so a reader never joins two events. The first time the log is
    /// created, `.rivet/` is synced too.
    pub fn log_append(
        &self,
        _lock: &WriterLock,
        name: &str,
        line: &[u8],
    ) -> Result<(), LogFailure> {
        let shown = store_shown(None, name);
        let fail = |e: std::io::Error| LogFailure::Append(io(ErrorCode::Io, &shown, e));
        let rivet = self.store_dir(None, false).map_err(fail)?.expect(".rivet");
        let cname = CString::new(name).expect("static log name");
        let created = match stat_at(rivet.as_raw_fd(), &cname) {
            Ok(_) => false,
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => true,
            Err(e) => return Err(fail(e)),
        };
        let mut file = open_regular_at(
            rivet.as_raw_fd(),
            &cname,
            libc::O_RDWR | libc::O_APPEND | libc::O_CREAT,
            0o644,
            &shown,
            Diagnostic::new(
                ErrorCode::PathRejected,
                format!("{shown}: not a regular file"),
            ),
        )
        .map_err(LogFailure::Append)?;
        if created {
            platform::sync_dir(rivet.as_raw_fd()).map_err(fail)?;
        }
        // Find the complete prefix without loading an unterminated tail.
        let len = file.metadata().map_err(fail)?.len();
        let mut last = *b"\n";
        if len > 0 {
            use std::os::unix::fs::FileExt;
            file.read_exact_at(&mut last, len - 1).map_err(fail)?;
        }
        if last[0] != b'\n' {
            let keep = log_complete_len(&file, len, LOG_CHUNK_BYTES).map_err(fail)?;
            file.set_len(keep).map_err(fail)?;
        }
        let mut whole = line.to_vec();
        whole.push(b'\n');
        if fault("receipt_append").is_err() {
            let _ = file.write_all(&whole[..whole.len() / 2]);
            return Err(fail(std::io::Error::other("injected receipt_append fault")));
        }
        file.write_all(&whole).map_err(fail)?;
        fault("receipt_sync")
            .and_then(|()| file.sync_all())
            .map_err(|e| LogFailure::Sync(io(ErrorCode::Io, &shown, e)))
    }

    /// Sync the log `.rivet/<name>`, for an event already in it whose own
    /// sync failed.
    pub fn log_sync(&self, name: &str) -> Result<(), Diagnostic> {
        let shown = store_shown(None, name);
        let fail = |e: std::io::Error| io(ErrorCode::Io, &shown, e);
        let rivet = self.store_dir(None, false).map_err(fail)?.expect(".rivet");
        hook("log_sync_open")?;
        let file = open_regular_at(
            rivet.as_raw_fd(),
            &CString::new(name).expect("static log name"),
            libc::O_RDONLY,
            0,
            &shown,
            Diagnostic::new(
                ErrorCode::PathRejected,
                format!("{shown}: not a regular file"),
            ),
        )?;
        fault("receipt_sync")
            .and_then(|()| file.sync_all())
            .map_err(fail)
    }

    /// The whole log `.rivet/<name>`, empty when it does not exist.
    pub fn log_read(&self, name: &str) -> Result<Vec<u8>, Diagnostic> {
        let shown = store_shown(None, name);
        let Some((file, _)) = self.log_open(name)? else {
            return Ok(vec![]);
        };
        let limit = log_read_limit();
        let (bytes, _) = read_regular(file, limit).map_err(|e| {
            e.diagnostic(
                &shown,
                format!("{shown}: not a regular file"),
                format!("{shown} is larger than {limit} bytes"),
            )
        })?;
        Ok(bytes)
    }

    /// Confined metadata inspection without loading the log's contents.
    pub(crate) fn log_size(&self, name: &str) -> Result<u64, Diagnostic> {
        Ok(self.log_open(name)?.map_or(0, |(_, meta)| meta.len()))
    }

    /// Visit complete lines newest first. `false` stops the scan. There is no
    /// total-size cap; the incomplete suffix is discarded without retaining it.
    pub(crate) fn log_visit_reverse(
        &self,
        name: &str,
        visit: impl FnMut(&[u8]) -> bool,
    ) -> Result<(), Diagnostic> {
        let Some((file, meta)) = self.log_open(name)? else {
            return Ok(());
        };
        let shown = store_shown(None, name);
        let limit = log_read_limit();
        hook("receipt_scan")?;
        visit_log_reverse(&file, meta.len(), LOG_CHUNK_BYTES, limit, visit).map_err(|e| {
            e.diagnostic(
                &shown,
                format!("{shown}: not a regular file"),
                format!("{shown}: complete log line is larger than {limit} bytes"),
            )
        })
    }

    fn log_open(&self, name: &str) -> Result<Option<(File, fs::Metadata)>, Diagnostic> {
        let shown = store_shown(None, name);
        let fail = |e: std::io::Error| io(ErrorCode::Io, &shown, e);
        let rivet = self.store_dir(None, false).map_err(fail)?.expect(".rivet");
        let file = match open_read(
            rivet.as_raw_fd(),
            &CString::new(name).expect("static log name"),
        ) {
            Ok(file) => file,
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(None),
            Err(e) => return Err(fail(e)),
        };
        let meta = file.metadata().map_err(fail)?;
        if !meta.is_file() {
            return Err(Diagnostic::new(
                ErrorCode::PathRejected,
                format!("{shown}: not a regular file"),
            ));
        }
        Ok(Some((file, meta)))
    }

    /// Sync a document and its directory, so a write that landed without a
    /// durable rename is durable before git reads it.
    pub fn sync_document(&self, rel: &str) -> Result<(), Diagnostic> {
        let loc = self.locate(rel)?;
        let file = open_write_target(&loc, rel)?;
        file.sync_all().map_err(|e| io(ErrorCode::Io, rel, e))?;
        platform::sync_dir(loc.dir.as_raw_fd()).map_err(|e| io(ErrorCode::Io, rel, e))
    }

    /// Confine a request path: relative, plain components, a Markdown
    /// extension, no symlinks on the way, a regular file at the end.
    fn locate(&self, rel: &str) -> Result<Located, Diagnostic> {
        let (loc, st) = self.locate_parent(rel)?;
        let reject =
            |why: &str| Diagnostic::new(ErrorCode::PathRejected, format!("{rel:?}: {why}"));
        let st = st.map_err(|e| match e.raw_os_error() {
            Some(libc::ENOENT) => {
                Diagnostic::new(ErrorCode::NotFound, format!("{rel:?} does not exist"))
            }
            Some(libc::ELOOP | libc::ENOTDIR) => {
                reject("symlinks and non-directories are not followed")
            }
            _ => io(ErrorCode::Io, rel, e),
        })?;
        if is_kind(&st, libc::S_IFLNK) {
            return Err(reject("symlinks are not followed"));
        }
        if !is_kind(&st, libc::S_IFREG) {
            return Err(reject("not a regular file"));
        }
        Ok(loc)
    }

    /// Whether two document paths name one file, as a case-insensitive volume
    /// or a bind mount can make them. A path that does not resolve names none:
    /// the operation's own checks refuse it afterwards, with their own error.
    pub(crate) fn same_file(&self, a: &str, b: &str) -> bool {
        let identity = |rel: &str| -> Option<(u64, u64)> {
            let (loc, st) = self.locate_parent(rel).ok()?;
            st.ok()?;
            let st = stat_at(loc.dir.as_raw_fd(), &loc.name).ok()?;
            Some((platform::device(&st), st.st_ino))
        };
        matches!((identity(a), identity(b)), (Some(one), Some(other)) if one == other)
    }

    /// The confined parent directory of a document that must not exist yet.
    fn locate_new(&self, rel: &str) -> Result<Located, Diagnostic> {
        let (loc, st) = self.locate_parent(rel).map_err(|e| {
            if e.code == ErrorCode::NotFound {
                Diagnostic::new(
                    ErrorCode::NotFound,
                    format!("{rel:?}: its directory does not exist; Rivet creates documents, not directories"),
                )
            } else {
                e
            }
        })?;
        match st {
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => Ok(loc),
            Err(e) => Err(io(ErrorCode::Io, rel, e)),
            Ok(_) => Err(Diagnostic::new(
                ErrorCode::AlreadyExists,
                format!("{rel:?} already exists"),
            )),
        }
    }

    /// Walk to a document's parent through `O_NOFOLLOW` descriptors; the
    /// final name's `fstatat` result is left to the caller.
    fn locate_parent(
        &self,
        rel: &str,
    ) -> Result<(Located, std::io::Result<libc::stat>), Diagnostic> {
        let reject =
            |why: &str| Diagnostic::new(ErrorCode::PathRejected, format!("{rel:?}: {why}"));
        let path = Path::new(rel);
        if rel.is_empty() || path.is_absolute() {
            return Err(reject("paths are relative to the project root"));
        }
        if !is_document_path(path) {
            return Err(reject("only .md and .markdown files are documents"));
        }
        let mut parts = vec![];
        for component in path.components() {
            let Component::Normal(part) = component else {
                return Err(reject("only plain path components are allowed"));
            };
            parts.push(CString::new(part.as_bytes()).map_err(|_| reject("path contains NUL"))?);
        }
        if parts[0].as_bytes() == b".rivet" {
            return Err(reject(".rivet holds configuration, not documents"));
        }
        let walk_error = |e: std::io::Error| match e.raw_os_error() {
            Some(libc::ENOENT) => {
                Diagnostic::new(ErrorCode::NotFound, format!("{rel:?} does not exist"))
            }
            Some(libc::ELOOP | libc::ENOTDIR) => {
                reject("symlinks and non-directories are not followed")
            }
            _ => io(ErrorCode::Io, rel, e),
        };
        let mut dir = self.fd.try_clone().map_err(walk_error)?;
        let name = parts.pop().expect("at least one component");
        let spelled =
            |dir: &OwnedFd, part: &CStr| match platform::spelled_as_stored(dir.as_raw_fd(), part) {
                Ok(true) => Ok(()),
                Ok(false) => Err(reject(&format!(
                    "{:?} is stored under another spelling; use the name as it is on disk",
                    part.to_string_lossy()
                ))),
                Err(e) => Err(walk_error(e)),
            };
        for part in &parts {
            let next = open_at(
                dir.as_raw_fd(),
                part,
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
                0,
            )
            .map_err(walk_error)?;
            spelled(&dir, part)?;
            dir = next;
        }
        let st = stat_at(dir.as_raw_fd(), &name);
        if st.is_ok() {
            spelled(&dir, &name)?;
        }
        Ok((Located { dir, name }, st))
    }

    /// Every regular file under the root, reached through descriptors and
    /// never through symlinks, as sorted relative paths; plus a diagnostic
    /// for each directory that could not be listed. Hidden entries, `target`
    /// and `node_modules` are skipped.
    fn open_dir(&self, rel: &str) -> std::io::Result<OwnedFd> {
        let mut dir = self.fd.try_clone()?;
        for part in rel.split('/').filter(|p| !p.is_empty()) {
            let part = CString::new(part).map_err(std::io::Error::other)?;
            dir = open_at(
                dir.as_raw_fd(),
                &part,
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
                0,
            )?;
        }
        Ok(dir)
    }

    pub fn list(&self) -> (Vec<String>, Vec<Diagnostic>) {
        self.list_with(&WalkFaults::default())
    }

    /// Create archive parents through held directory descriptors. Existing links
    /// and non-directories refuse; each new directory entry is synced.
    pub fn archive_mkdir(&self, _lock: &WriterLock, path: &str) -> Result<(), Diagnostic> {
        crate::delete_receipt::require_canonical(path)?;
        let config = crate::schema::load_config(self)?;
        if !config
            .archive_patterns()
            .iter()
            .any(|g| glob_reachable(g, path))
        {
            return Err(Diagnostic::new(
                ErrorCode::ArchiveCopyRefused,
                "directory does not lead to a configured archive",
            ));
        }
        let mut dir = self
            .fd
            .try_clone()
            .map_err(|e| io(ErrorCode::Io, path, e))?;
        for part in path.split('/') {
            let name = CString::new(part)
                .map_err(|e| Diagnostic::new(ErrorCode::PathRejected, e.to_string()))?;
            // An existing directory is checked for its spelling before anything
            // is made, so a refusal leaves nothing behind. One just made has the
            // requested name.
            let mut existed = stat_at(dir.as_raw_fd(), &name).is_ok();
            if !existed && unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o755) } != 0 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::EEXIST) {
                    return Err(io(ErrorCode::Io, path, error));
                }
                existed = true;
            }
            if existed
                && !platform::spelled_as_stored(dir.as_raw_fd(), &name)
                    .map_err(|e| io(ErrorCode::Io, path, e))?
            {
                return Err(Diagnostic::new(
                    ErrorCode::PathRejected,
                    format!("{path:?}: {part:?} is stored under another spelling"),
                ));
            }
            let next = open_at(
                dir.as_raw_fd(),
                &name,
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
                0,
            )
            .map_err(|e| io(ErrorCode::PathRejected, path, e))?;
            platform::sync_dir(dir.as_raw_fd()).map_err(|e| io(ErrorCode::Io, path, e))?;
            dir = next;
        }
        platform::sync_dir(dir.as_raw_fd()).map_err(|e| io(ErrorCode::Io, path, e))?;
        Ok(())
    }

    /// Snapshot enumeration refuses symlinks and incomplete names rather than omitting inputs.
    pub fn list_strict(&self) -> (Vec<String>, Vec<Diagnostic>) {
        self.list_with_policy(&WalkFaults::default(), true)
    }

    /// Snapshot enumeration restricted to the complete configured namespace.
    pub fn list_strict_scoped(&self, globs: &[String]) -> (Vec<String>, Vec<Diagnostic>) {
        self.list_strict_scoped_with(globs, &WalkFaults::default())
    }

    /// Explicit faults let coverage tests exercise unreadable paths even as root.
    pub fn list_strict_scoped_with(
        &self,
        globs: &[String],
        faults: &WalkFaults,
    ) -> (Vec<String>, Vec<Diagnostic>) {
        let (files, events) = self.observe_policy(globs, None, faults, true, None);
        let errors = events
            .iter()
            .filter_map(|e| e.strict_diagnostic(globs))
            .collect();
        (files, errors)
    }

    /// Bounded immutable policy discovery. Archive readers include skipped
    /// namespaces, so a relevant skipped entry is a refusal, never an absence.
    pub(crate) fn snapshot_files(
        &self,
        globs: &[String],
        archives: &[String],
    ) -> (Vec<String>, Vec<Diagnostic>) {
        self.snapshot_files_with(
            globs,
            archives,
            &WalkFaults::default(),
            50_000,
            8 * 1024 * 1024,
        )
    }

    fn snapshot_files_with(
        &self,
        globs: &[String],
        archives: &[String],
        faults: &WalkFaults,
        max_entries: usize,
        max_path_bytes: usize,
    ) -> (Vec<String>, Vec<Diagnostic>) {
        let (files, events) = self.observe_policy(
            globs,
            None,
            faults,
            true,
            Some(SnapshotWalk {
                archives,
                max_entries,
                max_path_bytes,
            }),
        );
        let errors = events
            .iter()
            .filter_map(|e| {
                let archive_gap = if e.native_name_hex.is_some() {
                    e.native_may_match_with(archives, true)
                } else {
                    e.matches(archives, e.path.as_deref().unwrap_or(""))
                };
                if e.reason == "limit"
                    || archive_gap
                        && (e.scope == "policy_excluded"
                            || e.is_gap(archives)
                            || e.native_name_hex.is_some())
                {
                    let mut d = e.diagnostic();
                    d.code = ErrorCode::PolicyConflict;
                    Some(d)
                } else {
                    e.strict_diagnostic(globs)
                }
            })
            .collect();
        (files, errors)
    }

    pub fn list_with(&self, faults: &WalkFaults) -> (Vec<String>, Vec<Diagnostic>) {
        self.list_with_policy(faults, false)
    }

    fn list_with_policy(
        &self,
        faults: &WalkFaults,
        strict: bool,
    ) -> (Vec<String>, Vec<Diagnostic>) {
        let globs = vec!["**".to_string()];
        if !strict {
            return self.documents(&globs, None, faults);
        }
        self.list_strict_scoped_with(&globs, faults)
    }

    /// Raw capture uses the same descriptor-confined document locator as writes.
    pub fn read_bytes(&self, rel: &str) -> Result<Vec<u8>, Diagnostic> {
        let loc = self.locate(rel)?;
        let file =
            open_read(loc.dir.as_raw_fd(), &loc.name).map_err(|e| io(ErrorCode::Io, rel, e))?;
        let (bytes, _) = read_regular(file, MAX_FILE_BYTES).map_err(|e| {
            e.diagnostic(
                rel,
                "not a regular file".into(),
                "document exceeds per-file capture cap".into(),
            )
            .with_path(rel)
        })?;
        Ok(bytes)
    }

    pub fn observe(
        &self,
        globs: &[String],
        paths: Option<&[String]>,
    ) -> (Vec<String>, Vec<WalkEvent>) {
        self.observe_with(globs, paths, &WalkFaults::default())
    }

    /// Observe matching Markdown documents with explicit local fault injection.
    pub fn observe_with(
        &self,
        globs: &[String],
        paths: Option<&[String]>,
        faults: &WalkFaults,
    ) -> (Vec<String>, Vec<WalkEvent>) {
        self.observe_policy(globs, paths, faults, false, None)
    }

    /// Matching documents and diagnostics for relevant coverage gaps and exclusions.
    pub fn documents(
        &self,
        globs: &[String],
        paths: Option<&[String]>,
        faults: &WalkFaults,
    ) -> (Vec<String>, Vec<Diagnostic>) {
        let (files, events) = self.observe_with(globs, paths, faults);
        let errors = events
            .iter()
            .filter_map(|e| e.document_diagnostic(globs))
            .collect();
        (files, errors)
    }

    /// [`Self::documents`], with the sorted paths whose stay ids the walk leaves
    /// unknown: what a strict walk of the same globs refuses. A hidden or build
    /// entry is outside every binding, so it is reported and not unknown.
    pub(crate) fn documents_and_unread(
        &self,
        globs: &[String],
    ) -> (
        Vec<String>,
        Vec<Diagnostic>,
        std::collections::BTreeSet<String>,
    ) {
        let (files, events) = self.observe_with(globs, None, &WalkFaults::default());
        let errors = events
            .iter()
            .filter_map(|e| e.document_diagnostic(globs))
            .collect();
        let unread = events
            .iter()
            .filter(|e| e.strict_diagnostic(globs).is_some())
            .map(|e| e.path.clone().unwrap_or_default())
            .collect();
        (files, errors, unread)
    }

    /// Injection is explicit and local to this call, so deterministic coverage tests
    /// work as root without changing process environment or relying on chmod.
    fn observe_policy(
        &self,
        globs: &[String],
        paths: Option<&[String]>,
        faults: &WalkFaults,
        strict: bool,
        snapshot: Option<SnapshotWalk<'_>>,
    ) -> (Vec<String>, Vec<WalkEvent>) {
        let mut files = vec![];
        let mut events = vec![];
        let mut stack = vec![String::new()];
        let (mut entries_seen, mut path_bytes) = (0usize, 0usize);
        let reachable = |rel: &str| {
            if let Some(paths) = paths {
                return paths
                    .iter()
                    .any(|p| rel.is_empty() || p.starts_with(&format!("{rel}/")));
            }
            globs.iter().any(|g| glob_reachable(g, rel))
        };
        while let Some(rel) = stack.pop() {
            if !reachable(&rel) {
                events.push(WalkEvent::excluded(
                    &rel,
                    "glob_pruned",
                    true,
                    "out_of_scope",
                ));
                continue;
            }
            let dir = if faults.directories.contains(&rel) {
                Err(std::io::Error::other("injected enumeration failure"))
            } else {
                self.open_dir(&rel)
            };
            let dir = match dir {
                Ok(d) => d,
                Err(e) => {
                    events.push(WalkEvent::failed(
                        Some(rel),
                        "open_directory",
                        e,
                        "in_scope",
                    ));
                    continue;
                }
            };
            let entries = match platform::read_dir(dir.as_raw_fd()) {
                Ok(e) => e,
                Err(e) => {
                    events.push(WalkEvent::failed(
                        Some(rel),
                        "read_directory",
                        e,
                        "in_scope",
                    ));
                    continue;
                }
            };
            if faults.entries.contains(&rel) {
                events.push(WalkEvent::failed(
                    Some(rel.clone()),
                    "read_entry",
                    std::io::Error::other("injected entry failure"),
                    "unknown",
                ));
            }
            for entry in entries {
                entries_seen = entries_seen.saturating_add(1);
                if snapshot
                    .as_ref()
                    .is_some_and(|s| entries_seen > s.max_entries)
                {
                    events.push(WalkEvent::snapshot_limit(&rel));
                    return (files, events);
                }

                if !strict
                    && (events.len() >= 160_000 || files.len() >= 10_000 || stack.len() >= 10_000)
                {
                    events.push(WalkEvent {
                        path: Some(rel.clone()),
                        operation: "enumerate".into(),
                        reason: "limit".into(),
                        scope: "in_scope".into(),
                        descendants_unknown: true,
                        native_name_hex: None,
                        error: Some(Diagnostic::new(
                            ErrorCode::LimitExceeded,
                            "walker entry cap exceeded",
                        )),
                    });
                    files.sort();
                    return (files, events);
                }
                let entry = match entry {
                    Ok(e) => e,
                    Err(e) => {
                        events.push(WalkEvent::failed(
                            Some(rel.clone()),
                            "read_entry",
                            e,
                            "unknown",
                        ));
                        continue;
                    }
                };
                let native = entry.file_name();
                path_bytes = path_bytes
                    .saturating_add(rel.len())
                    .saturating_add(usize::from(!rel.is_empty()))
                    .saturating_add(native.as_bytes().len());
                if snapshot
                    .as_ref()
                    .is_some_and(|s| path_bytes > s.max_path_bytes)
                {
                    events.push(WalkEvent::snapshot_limit(&rel));
                    return (files, events);
                }

                let Some(name) = native.to_str() else {
                    let mut e = WalkEvent::excluded(&rel, "non_utf8", true, "unknown");
                    match entry.file_type() {
                        Ok(kind) => e.descendants_unknown = kind.is_dir() || kind.is_symlink(),
                        Err(error) => {
                            e.operation = "file_type".into();
                            e.error = Some(io(ErrorCode::Io, "native entry file type", error));
                        }
                    }
                    e.native_name_hex = Some(
                        native
                            .as_bytes()
                            .iter()
                            .map(|b| format!("{b:02x}"))
                            .collect(),
                    );
                    events.push(e);
                    continue;
                };
                let child = if rel.is_empty() {
                    name.into()
                } else {
                    format!("{rel}/{name}")
                };
                // Strict discovery skips before stat; snapshot mode also observes
                // archive reachability of these excluded entries.
                if strict && let Some(reason) = skipped_component(name) {
                    if let Some(policy) = &snapshot {
                        let event = WalkEvent::excluded(&child, reason, true, "policy_excluded");
                        if event.matches(policy.archives, &child) {
                            events.push(event);
                        }
                    }
                    continue;
                }
                let kind = if faults.types.contains(&child) {
                    Err(std::io::Error::other("injected file type failure"))
                } else {
                    entry.file_type()
                };
                let kind = match kind {
                    Ok(k) => k,
                    Err(e) => {
                        events.push(WalkEvent::failed(
                            Some(child.clone()),
                            "file_type",
                            e,
                            if reachable(&child)
                                || (paths.is_none_or(|p| p.contains(&child))
                                    && globs.iter().any(|g| crate::schema::glob(g, &child)))
                            {
                                "in_scope"
                            } else {
                                "out_of_scope"
                            },
                        ));
                        continue;
                    }
                };
                let reason = if let Some(reason) = skipped_component(name) {
                    Some(reason)
                } else if kind.is_symlink() {
                    Some("symlink")
                } else if !kind.is_dir() && !kind.is_file() {
                    Some("nonregular")
                } else {
                    None
                };
                if let Some(reason) = reason {
                    // A symlink is never followed, so whatever it names is unknown.
                    events.push(WalkEvent::excluded(
                        &child,
                        reason,
                        kind.is_dir() || kind.is_symlink(),
                        "policy_excluded",
                    ));
                    continue;
                }
                if kind.is_dir() {
                    stack.push(child)
                } else if (strict || crate::analytics::safe_document_path(&child))
                    && globs.iter().any(|g| crate::schema::glob(g, &child))
                    && paths.is_none_or(|p| p.contains(&child))
                {
                    files.push(child)
                }
            }
        }
        files.sort();
        events.sort_by_key(|e| serde_json::to_string(e).expect("event JSON"));
        (files, events)
    }

    /// Atomically publish an immutable, bounded bundle under .rivet/exports.
    /// Every component is opened relative to held descriptors, without symlinks.
    /// A failure before the rename removes the staging directory, as
    /// `BundleStage` describes.
    pub fn publish_bundle(
        &self,
        name: &str,
        members: &[(String, Vec<u8>)],
    ) -> Result<(), Diagnostic> {
        if !crate::analytics::plain(name) {
            return Err(Diagnostic::new(
                ErrorCode::PathRejected,
                "bundle name must be plain",
            ));
        }
        let rivet = open_dir_at(self.fd.as_raw_fd(), c".rivet").map_err(bundle_failed)?;
        ensure_dir_at(rivet.as_raw_fd(), c"exports").map_err(bundle_failed)?;
        let exports = open_dir_at(rivet.as_raw_fd(), c"exports").map_err(bundle_failed)?;
        let target = CString::new(name).unwrap();
        let taken = || {
            Diagnostic::new(
                ErrorCode::AlreadyExists,
                format!("export bundle {name:?} already exists; nothing written"),
            )
        };
        match stat_at(exports.as_raw_fd(), &target) {
            Ok(_) => return Err(taken()),
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {}
            Err(e) => return Err(bundle_failed(e)),
        }
        let mut stage = BundleStage::new(&exports, temp_name(&target))?;
        let published = stage
            .write(members)
            .and_then(|()| hook("bundle_staged"))
            .and_then(|()| {
                // NOREPLACE prevents overwriting a previous immutable capture.
                fault("bundle_rename")
                    .and_then(|()| {
                        let dir = exports.as_raw_fd();
                        rename_noreplace(dir, &stage.name, dir, &target)
                    })
                    .and_then(|()| fault("bundle_renamed"))
                    .map_err(|e| {
                        if e.raw_os_error() == Some(libc::EEXIST) {
                            taken()
                        } else if stage.is_staged().unwrap_or(false) {
                            bundle_failed(e)
                        } else {
                            io(
                                ErrorCode::CommitUncertain,
                                "bundle rename reported failure; check for the bundle before retrying",
                                e,
                            )
                        }
                    })
            });
        if let Err(e) = published {
            return Err(staging_left(e, &stage.name, stage.remove()));
        }
        exports.sync_all().map_err(|e| {
            io(
                ErrorCode::CommitUncertain,
                "bundle published but directory sync failed",
                e,
            )
        })?;
        Ok(())
    }

    pub fn read(&self, rel: &str) -> Result<String, Diagnostic> {
        let loc = self.locate(rel)?;
        read_at(&loc, rel)
    }

    /// [`Self::read`] of a file the operation targets: a refusal over its
    /// bytes says where.
    pub(crate) fn read_target(&self, rel: &str) -> Result<String, Diagnostic> {
        self.read(rel).map_err(|mut e| {
            e.apply_site(rel);
            e
        })
    }

    /// Raw bytes and permission bits of a document, through the same
    /// confinement as every read; `None` when it does not exist.
    pub fn read_raw(&self, rel: &str) -> Result<Option<(Vec<u8>, u32)>, Diagnostic> {
        let loc = match self.locate(rel) {
            Ok(loc) => loc,
            Err(e) if e.code == ErrorCode::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let file =
            open_read(loc.dir.as_raw_fd(), &loc.name).map_err(|e| io(ErrorCode::Io, rel, e))?;
        let (bytes, meta) = read_regular(file, MAX_FILE_BYTES).map_err(|e| {
            let nonregular = matches!(e, ReadFailure::NotRegular);
            let d = e.diagnostic(
                rel,
                "not a regular file".into(),
                format!("{rel:?} is larger than {MAX_FILE_BYTES} bytes"),
            );
            if nonregular { d.with_path(rel) } else { d }
        })?;
        Ok(Some((bytes, meta.permissions().mode())))
    }

    pub fn lock(&self, timeout: Duration) -> Result<WriterLock, Diagnostic> {
        let fail = |e| io(ErrorCode::Io, "open .rivet/lock", e);
        let rivet = open_at(
            self.fd.as_raw_fd(),
            &CString::new(".rivet").expect("static"),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
            0,
        )
        .map_err(fail)?;
        let file = File::from(
            open_at(
                rivet.as_raw_fd(),
                &CString::new("lock").expect("static"),
                libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW,
                0o644,
            )
            .map_err(fail)?,
        );
        let deadline = Instant::now() + timeout;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(WriterLock { _file: file }),
                Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(fs::TryLockError::WouldBlock) => {
                    return Err(Diagnostic::new(
                        ErrorCode::LockTimeout,
                        "another Rivet writer holds the project lock",
                    ));
                }
                Err(fs::TryLockError::Error(e)) => return Err(io(ErrorCode::Io, "lock", e)),
            }
        }
    }

    /// Replace `rel` with `candidate` while holding the writer lock. `expected`
    /// is what the caller read under that lock; a difference means an outside
    /// writer changed the file and nothing is written.
    pub fn replace(
        &self,
        _lock: &WriterLock,
        rel: &str,
        expected: &str,
        candidate: &str,
    ) -> Result<Commit, Diagnostic> {
        let loc = self.locate(rel)?;
        let dir = loc.dir.as_raw_fd();
        use std::os::unix::fs::MetadataExt;
        let target = open_write_target(&loc, rel)?;
        let carried = check_metadata(&target, rel)?;
        drop(target);
        let Carried {
            metadata, label, ..
        } = &carried;
        let staged = stage_document(&loc, rel, candidate, 0o600, |file| {
            let mode = (|| {
                // A setgid parent can give the temporary inode a different group
                // even when the original file has the process's effective group.
                if file.metadata()?.gid() != metadata.gid() {
                    fault("restore_group")?;
                    // SAFETY: a held file descriptor; -1 leaves its uid unchanged.
                    check(unsafe { libc::fchown(file.as_raw_fd(), !0, metadata.gid()) })?;
                }
                file.set_permissions(fs::Permissions::from_mode(metadata.mode() & 0o777))
            })();
            mode.map_err(staging_failed)?;
            #[cfg(target_os = "macos")]
            apply_apple(file, &carried.apple, rel)?;
            // Before any content: the candidate never sits under another label.
            apply_label(file, label.as_deref(), rel)
        })?;
        let temp = &staged.name;
        let unlink = || {
            remove_temp(dir, &staged);
        };
        // Best-effort outside-edit check; the gap to rename remains. The
        // metadata comes from the descriptor the bytes were read through.
        let rechecked = read_held(&loc, rel).and_then(|(now, held)| {
            if now != expected {
                return Err(Diagnostic::new(
                    ErrorCode::ExternalChange,
                    "the file changed outside Rivet while this write was prepared; nothing written",
                ));
            }
            recheck_metadata(&held, rel, &carried)
        });
        if let Err(mut e) = rechecked {
            unlink();
            // Located from this read of the held directory, the one the rename
            // goes to: resolving the path again could check another.
            e.apply_site(rel);
            return Err(e);
        }
        if let Err(e) = hook("rename_ready") {
            unlink();
            return Err(e);
        }
        COMMIT_STARTED.store(true, Ordering::SeqCst);
        let renamed = fault("rename").and_then(|()| {
            // SAFETY: both names are NUL-terminated and relative to one descriptor.
            check(unsafe { libc::renameat(dir, temp.as_ptr(), dir, loc.name.as_ptr()) }).map(drop)
        });
        if let Err(e) = renamed {
            unlink();
            return match read_at(&loc, rel) {
                Ok(now) if now == expected => {
                    COMMIT_STARTED.store(false, Ordering::SeqCst);
                    Err(io(ErrorCode::Io, "rename", e))
                }
                _ => Err(io(
                    ErrorCode::CommitUncertain,
                    "rename reported failure; re-read before retrying",
                    e,
                )),
            };
        }
        Ok(sync_document_directory(dir))
    }
}

#[doc(hidden)]
impl Project {
    /// Create `rel` holding `candidate` while holding the writer lock. The
    /// parent directory must exist. Publication is `renameat2` with
    /// `RENAME_NOREPLACE`, so a file that appears meanwhile, from any
    /// writer, is never overwritten: the create is refused as
    /// `already_exists` with nothing written.
    pub fn create(
        &self,
        _lock: &WriterLock,
        rel: &str,
        candidate: &str,
    ) -> Result<Commit, Diagnostic> {
        let loc = self.locate_new(rel)?;
        let dir = loc.dir.as_raw_fd();
        let staged = stage_document(&loc, rel, candidate, 0o644, |_| Ok(()))?;
        let temp = &staged.name;
        let unlink = || {
            remove_temp(dir, &staged);
        };
        COMMIT_STARTED.store(true, Ordering::SeqCst);
        let renamed = fault("rename").and_then(|()| rename_noreplace(dir, temp, dir, &loc.name));
        if let Err(e) = renamed {
            unlink();
            // EEXIST: the temporary file never took the name, and whatever is
            // there is someone else's. Otherwise the name is checked: still
            // absent means nothing of this write is visible.
            let absent = e.raw_os_error() == Some(libc::EEXIST)
                || stat_at(dir, &loc.name).is_err_and(|s| s.raw_os_error() == Some(libc::ENOENT));
            if !absent && e.raw_os_error() != Some(libc::EEXIST) {
                return Err(io(
                    ErrorCode::CommitUncertain,
                    "rename reported failure; re-read before retrying",
                    e,
                ));
            }
            COMMIT_STARTED.store(false, Ordering::SeqCst);
            return Err(if e.raw_os_error() == Some(libc::EEXIST) {
                Diagnostic::new(
                    ErrorCode::AlreadyExists,
                    format!("{rel:?} appeared while this create was prepared; nothing written"),
                )
            } else {
                io(ErrorCode::Io, "rename", e)
            });
        }
        Ok(sync_document_directory(dir))
    }
}

/// Write and sync a candidate, then check the editor lock before publication.
/// Callers choose the creation mode and any group, permission or label
/// adjustment, made before the content is written.
/// On success they own cleanup of the returned temporary name.
/// A temporary file and the descriptor it was written through.
struct Staged {
    name: CString,
    file: File,
}

fn stage_document(
    loc: &Located,
    rel: &str,
    candidate: &str,
    mode: libc::c_uint,
    adjust: impl FnOnce(&File) -> Result<(), Diagnostic>,
) -> Result<Staged, Diagnostic> {
    let dir = loc.dir.as_raw_fd();
    let name = temp_name(&loc.name);
    let file = File::from(
        open_at(
            dir,
            &name,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW,
            mode,
        )
        .map_err(staging_failed)?,
    );
    let mut staged = Staged { name, file };
    let ready = adjust(&staged.file)
        .and_then(|()| {
            staged
                .file
                .write_all(candidate.as_bytes())
                .and_then(|()| staged.file.sync_all())
                .map_err(staging_failed)
        })
        .and_then(|()| hook("before_rename"))
        // An Emacs buffer with unsaved changes would later save its stale
        // copy over this write, including when the file does not exist yet.
        .and_then(|()| crate::editor_lock::check(dir, &loc.name, rel));
    if let Err(e) = ready {
        remove_temp(dir, &staged);
        return Err(e);
    }
    Ok(staged)
}

/// Remove a temporary file that was not published. On macOS one can carry an
/// access list or flags, copied from the original or inherited from its
/// directory, that deny removing it. When the name still holds the file this
/// process wrote, they are dropped through its own descriptor and the removal
/// is tried again; nothing else is ever opened or changed.
fn remove_temp(dir: RawFd, staged: &Staged) {
    // SAFETY: valid descriptor and NUL-terminated name.
    let removed = unsafe { libc::unlinkat(dir, staged.name.as_ptr(), 0) } == 0;
    #[cfg(target_os = "macos")]
    if !removed
        && matches!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EACCES | libc::EPERM)
        )
    {
        // SAFETY: a zeroed stat is a valid out-parameter.
        let mut held: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: the staged descriptor and an owned out-parameter.
        let same = unsafe { libc::fstat(staged.file.as_raw_fd(), &mut held) } == 0
            && stat_at(dir, &staged.name)
                .is_ok_and(|st| (st.st_dev, st.st_ino) == (held.st_dev, held.st_ino));
        if same && platform::clear_protection(staged.file.as_raw_fd()).is_ok() {
            // SAFETY: as above.
            unsafe { libc::unlinkat(dir, staged.name.as_ptr(), 0) };
        }
    }
    let _ = removed;
}

fn bundle_failed(e: std::io::Error) -> Diagnostic {
    io(ErrorCode::Io, "bundle", e)
}

/// An export bundle being written under a hidden name beside its final one,
/// with a record of every entry made, so that removing it takes those only.
///
/// That holds among Rivet processes, which never touch each other's staging
/// directories. Another program that replaces an entry while the export runs is
/// outside it: `mkdirat` returns no descriptor and nothing unlinks by one, so a
/// replacement between making an entry and first checking it, or between the
/// last check and the removal, can go unseen. The identity checks are best
/// effort there; a mismatch they see is left in place, and the error names the
/// staging directory.
struct BundleStage<'a> {
    exports: &'a File,
    name: CString,
    root: File,
    /// Directories made below the root, each after its parent.
    dirs: Vec<StagedDir>,
    /// Files made: the directory holding it, its name, and its state once
    /// written.
    files: Vec<(Option<usize>, CString, libc::stat)>,
}

/// `parent` indexes [`BundleStage::dirs`]; `None` is the staging root.
struct StagedDir {
    parent: Option<usize>,
    name: CString,
    dir: File,
}

impl<'a> BundleStage<'a> {
    fn new(exports: &'a File, name: CString) -> Result<Self, Diagnostic> {
        match hold_new_dir(exports.as_raw_fd(), &name) {
            Ok(root) => Ok(BundleStage {
                exports,
                name,
                root,
                dirs: vec![],
                files: vec![],
            }),
            Err((e, removed)) => Err(staging_left(bundle_failed(e), &name, removed)),
        }
    }

    fn dir(&self, at: Option<usize>) -> &File {
        at.map_or(&self.root, |i| &self.dirs[i].dir)
    }

    /// Write and sync every member.
    fn write(&mut self, members: &[(String, Vec<u8>)]) -> Result<(), Diagnostic> {
        for (path, bytes) in members {
            let parts: Vec<_> = path.split('/').collect();
            if parts
                .iter()
                .any(|p| p.is_empty() || *p == "." || *p == ".." || p.contains('\0'))
            {
                return Err(Diagnostic::new(
                    ErrorCode::PathRejected,
                    "invalid bundle member",
                ));
            }
            self.write_member(&parts, bytes).map_err(bundle_failed)?;
        }
        self.root.sync_all().map_err(bundle_failed)
    }

    fn write_member(&mut self, parts: &[&str], bytes: &[u8]) -> std::io::Result<()> {
        let (name, dirs) = parts.split_last().expect("split yields one part");
        let mut parent = None;
        for name in dirs {
            parent = Some(self.subdirectory(parent, CString::new(*name)?)?);
        }
        let name = CString::new(*name)?;
        let mut file = File::from(open_at(
            self.dir(parent).as_raw_fd(),
            &name,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW,
            0o600,
        )?);
        let written = fault("bundle_member")
            .and_then(|()| file.write_all(bytes))
            .and_then(|()| file.sync_all());
        self.files.push((parent, name, stat_held(&file)?));
        written?;
        self.dir(parent).sync_all()
    }

    fn subdirectory(&mut self, parent: Option<usize>, name: CString) -> std::io::Result<usize> {
        let made = |d: &StagedDir| d.parent == parent && d.name == name;
        if let Some(found) = self.dirs.iter().position(made) {
            return Ok(found);
        }
        // One that could not be removed keeps the staging directory, whose
        // own removal then reports it.
        let dir = hold_new_dir(self.dir(parent).as_raw_fd(), &name).map_err(|(e, _)| e)?;
        self.dirs.push(StagedDir { parent, name, dir });
        Ok(self.dirs.len() - 1)
    }

    /// Whether the staging name still holds the staging directory, so that it
    /// was not published.
    fn is_staged(&self) -> std::io::Result<bool> {
        fault("bundle_identity")?;
        let named = stat_at(self.exports.as_raw_fd(), &self.name)?;
        Ok(same_inode(&named, &stat_held(&self.root)?))
    }

    /// Remove the staging directory and the entries made in it. Anything seen
    /// to be something else stays, and so does the directory then. A bundle that
    /// was published no longer has the staging name and is left whole.
    fn remove(&self) -> std::io::Result<()> {
        match self.is_staged() {
            Ok(true) => {}
            Ok(false) => return Err(std::io::Error::other("something else has its name")),
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(()),
            Err(e) => return Err(e),
        }
        fault("bundle_cleanup")?;
        // Each entry is tried; the first failure explains a directory left.
        let mut left = Ok(());
        for (parent, name, made) in &self.files {
            let own = |st: &libc::stat| same_unheld_file(st, made);
            left = left.and(remove_own(self.dir(*parent).as_raw_fd(), name, own, 0));
        }
        for made in self.dirs.iter().rev() {
            let holder = self.dir(made.parent).as_raw_fd();
            left = left.and(remove_held_dir(holder, &made.name, &made.dir));
        }
        remove_held_dir(self.exports.as_raw_fd(), &self.name, &self.root)
            .or_else(|e| left.and(Err(e)))
    }
}

/// Make a directory and hold it open. One that cannot be opened is removed
/// again, and the error comes with how that went. What the name holds at the
/// first `stat_at` is taken for the directory made.
fn hold_new_dir(dir: RawFd, name: &CStr) -> Result<File, (std::io::Error, std::io::Result<()>)> {
    make_dir_at(dir, name).map_err(|e| (e, Ok(())))?;
    let made = stat_at(dir, name);
    let opened = hook("bundle_made")
        .map_err(|e| std::io::Error::other(e.message))
        .and_then(|()| fault("bundle_open"))
        .and_then(|()| open_dir_at(dir, name));
    let held = opened.and_then(|held| match &made {
        Ok(made) if same_unheld_file(&stat_held(&held)?, made) => Ok(held),
        _ => Err(std::io::Error::other(
            "the new directory was replaced before it was opened",
        )),
    });
    held.map_err(|e| {
        let removed = fault("bundle_cleanup").and(made).and_then(|made| {
            let own = |st: &libc::stat| same_unheld_file(st, &made);
            remove_own(dir, name, own, libc::AT_REMOVEDIR)
        });
        (e, removed)
    })
}

/// Remove an empty directory if its name still holds the one held open.
fn remove_held_dir(parent: RawFd, name: &CStr, dir: &File) -> std::io::Result<()> {
    let held = stat_held(dir)?;
    remove_own(parent, name, |st| same_inode(st, &held), libc::AT_REMOVEDIR)
}

/// `error`, naming the staging directory when it could not be removed.
fn staging_left(mut error: Diagnostic, name: &CStr, removed: std::io::Result<()>) -> Diagnostic {
    if let Err(e) = removed {
        error.message += &format!(
            "; its staging directory .rivet/exports/{} was not removed: {e}",
            name.to_string_lossy()
        );
    }
    error
}

fn staging_failed(e: std::io::Error) -> Diagnostic {
    io(ErrorCode::Io, "write temporary file", e)
}

/// The new bytes are visible; a sync failure cannot be retry-safe.
fn sync_document_directory(dir: RawFd) -> Commit {
    let _ = hook("after_rename");
    let synced = fault("dir_sync").and_then(|()| platform::sync_dir(dir));
    match synced {
        Ok(()) => Commit::Applied,
        Err(_) => Commit::AppliedNotDurable,
    }
}

/// Traverse a fixed descriptor snapshot in bounded blocks, newest first.
fn reverse_log_chunks(
    file: &File,
    mut end: u64,
    chunk_bytes: usize,
    mut visit: impl FnMut(u64, &[u8]) -> Result<bool, ReadFailure>,
) -> Result<(), ReadFailure> {
    use std::os::unix::fs::FileExt;
    let mut chunk = vec![0; chunk_bytes];
    while end > 0 {
        let count = end.min(chunk_bytes as u64) as usize;
        end -= count as u64;
        file.read_exact_at(&mut chunk[..count], end)
            .map_err(ReadFailure::Io)?;
        if !visit(end, &chunk[..count])? {
            break;
        }
    }
    Ok(())
}

/// The offset after the last newline, or zero for an entirely partial log.
fn log_complete_len(file: &File, len: u64, chunk_bytes: usize) -> std::io::Result<u64> {
    let mut keep = 0;
    reverse_log_chunks(file, len, chunk_bytes, |offset, chunk| {
        if let Some(i) = chunk.iter().rposition(|b| *b == b'\n') {
            keep = offset + i as u64 + 1;
            return Ok(false);
        }
        Ok(true)
    })
    .map_err(|e| match e {
        ReadFailure::Io(e) => e,
        _ => unreachable!("block traversal only fails on I/O"),
    })?;
    Ok(keep)
}

fn visit_log_reverse(
    file: &File,
    len: u64,
    chunk_bytes: usize,
    line_limit: u64,
    mut visit: impl FnMut(&[u8]) -> bool,
) -> Result<(), ReadFailure> {
    let mut complete = false;
    let mut stopped = false;
    let mut line = vec![];
    reverse_log_chunks(file, len, chunk_bytes, |_, chunk| {
        for &byte in chunk.iter().rev() {
            if !complete {
                // The final unterminated suffix is never a receipt, however long.
                complete = byte == b'\n';
            } else if byte == b'\n' {
                line.reverse();
                if !visit(&line) {
                    stopped = true;
                    return Ok(false);
                }
                line.clear();
            } else {
                if line.len() as u64 >= line_limit {
                    return Err(ReadFailure::TooLarge);
                }
                line.push(byte);
            }
        }
        Ok(true)
    })?;
    if complete && !stopped && !line.is_empty() {
        line.reverse();
        visit(&line);
    }
    Ok(())
}

/// All descriptor-relative reads refuse symlinks and avoid blocking on special files.
pub(crate) fn open_read(dir: RawFd, name: &CStr) -> std::io::Result<File> {
    open_at(
        dir,
        name,
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        0,
    )
    .map(File::from)
}

/// Open without waiting on a special file, then validate the held descriptor.
/// O_NONBLOCK has no effect on regular-file I/O and can remain set.
fn open_regular_at(
    dir: RawFd,
    name: &CStr,
    flags: libc::c_int,
    mode: libc::c_uint,
    shown: &str,
    refusal: Diagnostic,
) -> Result<File, Diagnostic> {
    let fail = |e| io(ErrorCode::Io, shown, e);
    let file = File::from(
        open_at(dir, name, flags | libc::O_NOFOLLOW | libc::O_NONBLOCK, mode).map_err(fail)?,
    );
    if !file.metadata().map_err(fail)?.is_file() {
        return Err(refusal);
    }
    Ok(file)
}

/// Recheck the opened write target: locate's earlier stat cannot pin its kind.
fn open_write_target(loc: &Located, rel: &str) -> Result<File, Diagnostic> {
    hook("write_target_open")?;
    open_regular_at(
        loc.dir.as_raw_fd(),
        &loc.name,
        libc::O_RDONLY,
        0,
        rel,
        Diagnostic::new(
            ErrorCode::TargetNotRegular,
            format!("{rel:?}: write target is not a regular file; nothing written"),
        )
        .with_path(rel),
    )
}

#[derive(Debug)]
pub(crate) enum ReadFailure {
    Io(std::io::Error),
    NotRegular,
    TooLarge,
}

impl ReadFailure {
    fn diagnostic(self, path: &str, not_regular: String, too_large: String) -> Diagnostic {
        match self {
            Self::Io(e) => io(ErrorCode::Io, path, e),
            Self::NotRegular => Diagnostic::new(ErrorCode::PathRejected, not_regular),
            Self::TooLarge => Diagnostic::new(ErrorCode::LimitExceeded, too_large),
        }
    }
}

/// Check the opened descriptor, then capture at most cap + 1 bytes to detect overflow.
pub(crate) fn read_regular(file: File, cap: u64) -> Result<(Vec<u8>, fs::Metadata), ReadFailure> {
    let meta = file.metadata().map_err(ReadFailure::Io)?;
    if !meta.is_file() {
        return Err(ReadFailure::NotRegular);
    }
    let mut bytes = vec![];
    file.take(cap.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(ReadFailure::Io)?;
    if bytes.len() as u64 > cap {
        return Err(ReadFailure::TooLarge);
    }
    Ok((bytes, meta))
}

fn read_at(loc: &Located, rel: &str) -> Result<String, Diagnostic> {
    let file = open_read(loc.dir.as_raw_fd(), &loc.name).map_err(|e| io(ErrorCode::Io, rel, e))?;
    read_text(file, rel)
}

/// [`read_at`], keeping the opened file for checks of the same inode.
fn read_held(loc: &Located, rel: &str) -> Result<(String, File), Diagnostic> {
    let file = open_read(loc.dir.as_raw_fd(), &loc.name).map_err(|e| io(ErrorCode::Io, rel, e))?;
    let held = file.try_clone().map_err(|e| io(ErrorCode::Io, rel, e))?;
    Ok((read_text(file, rel)?, held))
}

fn read_text(file: File, rel: &str) -> Result<String, Diagnostic> {
    let (bytes, _) = read_regular(file, MAX_FILE_BYTES).map_err(|e| {
        e.diagnostic(
            rel,
            "not a regular file".into(),
            format!("{rel:?} is larger than {MAX_FILE_BYTES} bytes"),
        )
    })?;
    String::from_utf8(bytes).map_err(|e| {
        let at = e.utf8_error().valid_up_to();
        Diagnostic::new(
            ErrorCode::UnsupportedSyntax,
            format!("{rel:?} is not UTF-8"),
        )
        .with_site(e.as_bytes(), at, SyntaxCause::NotUtf8)
    })
}

/// What a replacement records of the file it replaces: the group and
/// permission bits in `metadata`, which it takes over with the SELinux label
/// (and on macOS the extended attributes, access list and flags), and the link
/// count, owner and attribute names it refuses on.
struct Carried {
    metadata: fs::Metadata,
    /// Sorted.
    names: Vec<Vec<u8>>,
    label: Option<Vec<u8>>,
    /// What makes the file unsafe to replace on this platform.
    locked: Option<&'static str>,
    #[cfg(target_os = "macos")]
    apple: AppleMetadata,
}

/// The extended attributes, by name, and the access control list a macOS file
/// carries. macOS puts attributes on ordinary files (a download's quarantine,
/// an editor's text encoding), so refusing them would refuse those files.
#[cfg(target_os = "macos")]
#[derive(Debug)]
struct AppleMetadata {
    attributes: Vec<(CString, Vec<u8>)>,
    acl: Option<CString>,
    /// The file's flags without [`SYSTEM_FLAGS`].
    flags: u32,
}

/// The system may set it on the replacement itself, and may refuse to let a
/// process set it, so it is carried where it can be and never compared.
#[cfg(target_os = "macos")]
const PROVENANCE: &[u8] = b"com.apple.provenance";

/// Flags the system sets and no user can: compression, document tracking and
/// the archive bit (which exFAT keeps for its own files).
#[cfg(target_os = "macos")]
const SYSTEM_FLAGS: u32 = libc::UF_COMPRESSED | libc::UF_TRACKED | libc::SF_ARCHIVED;

#[cfg(target_os = "macos")]
impl AppleMetadata {
    /// Equal but for the provenance attribute.
    fn same_as(&self, other: &AppleMetadata) -> bool {
        let compared = |m: &AppleMetadata| {
            m.attributes
                .iter()
                .filter(|(name, _)| name.as_bytes() != PROVENANCE)
                .cloned()
                .collect::<Vec<_>>()
        };
        compared(self) == compared(other) && self.acl == other.acl && self.flags == other.flags
    }
}

#[cfg(target_os = "macos")]
fn apple_metadata(file: &File) -> std::io::Result<AppleMetadata> {
    let names = attribute_names(file)?;
    let mut attributes = vec![];
    for name in names.split(|b| *b == 0).filter(|n| !n.is_empty()) {
        let name = CString::new(name).expect("split at NUL");
        let mut value = vec![0u8; MAX_ATTRIBUTE_BYTES];
        let len = platform::get_attribute(file.as_raw_fd(), &name, &mut value)?;
        value.truncate(len);
        attributes.push((name, value));
    }
    attributes.sort();
    Ok(AppleMetadata {
        attributes,
        acl: platform::acl_text(file.as_raw_fd())?,
        flags: platform::file_flags(file.as_raw_fd())? & !SYSTEM_FLAGS,
    })
}

/// Give the temporary file the original's attributes and list, then read them
/// back: a replacement that would lose or change one is refused.
#[cfg(target_os = "macos")]
fn apply_apple(file: &File, carried: &AppleMetadata, rel: &str) -> Result<(), Diagnostic> {
    let refuse = |why: String| {
        Diagnostic::new(
            ErrorCode::PathRejected,
            format!("{rel:?}: its extended attributes or access list cannot be carried: {why}"),
        )
    };
    let fd = file.as_raw_fd();
    for (name, value) in &carried.attributes {
        match platform::set_attribute(fd, name, value) {
            Ok(()) => {}
            Err(_) if name.as_bytes() == PROVENANCE => {}
            Err(e) => return Err(refuse(format!("{}: {e}", name.to_string_lossy()))),
        }
    }
    if let Some(acl) = &carried.acl {
        platform::set_acl_text(fd, acl).map_err(|e| refuse(e.to_string()))?;
    }
    let flags = platform::file_flags(fd).map_err(|e| refuse(e.to_string()))?;
    let wanted = (flags & SYSTEM_FLAGS) | carried.flags;
    if flags != wanted {
        platform::set_file_flags(fd, wanted).map_err(|e| refuse(format!("file flags: {e}")))?;
    }
    let now = apple_metadata(file).map_err(|e| refuse(e.to_string()))?;
    if !now.same_as(carried) {
        return Err(refuse(
            "the replacement reads back differently, as when its directory gives new files an access list"
                .into(),
        ));
    }
    Ok(())
}

impl Carried {
    fn read(file: &File, rel: &str) -> Result<Self, Diagnostic> {
        let unreadable =
            |why: String| Diagnostic::new(ErrorCode::PathRejected, format!("{rel:?}: {why}"));
        let metadata = file.metadata().map_err(|e| io(ErrorCode::Io, rel, e))?;
        let names = attribute_names(file)
            .map_err(|e| unreadable(format!("its extended attributes cannot be listed: {e}")))?;
        let mut names: Vec<Vec<u8>> = names
            .split(|b| *b == 0)
            .filter(|n| !n.is_empty())
            .map(<[u8]>::to_vec)
            .collect();
        names.sort();
        let label = read_label(file, rel)?;
        let locked = platform::unlisted_metadata(file.as_raw_fd())
            .map_err(|e| unreadable(format!("its metadata cannot be read: {e}")))?;
        #[cfg(target_os = "macos")]
        let apple = apple_metadata(file).map_err(|e| {
            unreadable(format!(
                "its extended attributes or access list cannot be read: {e}"
            ))
        })?;
        Ok(Carried {
            metadata,
            names,
            label,
            locked,
            #[cfg(target_os = "macos")]
            apple,
        })
    }

    /// Why a replacement could not preserve this file's identity.
    fn refusal(&self) -> Option<&'static str> {
        use std::os::unix::fs::MetadataExt;
        if self.metadata.nlink() != 1 {
            return Some("hard-linked files are not written");
        }
        // SAFETY: geteuid has no preconditions.
        if self.metadata.uid() != unsafe { libc::geteuid() } {
            return Some("owned by another user; replacement would change ownership");
        }
        if self.metadata.mode() & 0o7000 != 0 {
            return Some("setuid, setgid or sticky bits are not preserved");
        }
        if let Some(why) = self.locked {
            return Some(why);
        }
        let carried = label_attribute();
        // Under a test's stand-in, an SELinux host still lists the real label.
        // macOS carries every attribute instead.
        if cfg!(target_os = "linux")
            && self.names.iter().any(|name| {
                name.as_slice() != carried.to_bytes() && name.as_slice() != SELINUX_LABEL.to_bytes()
            })
        {
            return Some("extended attributes or ACLs are not preserved");
        }
        if self.label.is_none()
            && self
                .names
                .iter()
                .any(|n| n.as_slice() == carried.to_bytes())
        {
            return Some("its SELinux label is listed but cannot be read");
        }
        None
    }
}

/// Refuse writes whose replacement could not preserve the file's identity.
/// An SELinux label is the one extended attribute a replacement carries over.
fn check_metadata(file: &File, rel: &str) -> Result<Carried, Diagnostic> {
    let carried = Carried::read(file, rel)?;
    match carried.refusal() {
        Some(why) => Err(Diagnostic::new(
            ErrorCode::PathRejected,
            format!("{rel:?}: {why}"),
        )),
        None => Ok(carried),
    }
}

/// Before the rename, check the target again: a file `check_metadata` would
/// refuse now, or one whose recorded metadata moved, changed while the write
/// was prepared. Times are not compared; they cannot change what is carried.
fn recheck_metadata(file: &File, rel: &str, recorded: &Carried) -> Result<(), Diagnostic> {
    use std::os::unix::fs::MetadataExt;
    let now = Carried::read(file, rel)?;
    let changed = |what: &str, why: &str| {
        Err(Diagnostic::new(
            ErrorCode::ExternalChange,
            format!(
                "{what} changed outside Rivet while this write was prepared{why}; nothing written"
            ),
        ))
    };
    if let Some(why) = now.refusal() {
        return changed("the file", &format!(" ({why})"));
    }
    let mut moved = vec![];
    if now.metadata.mode() & 0o7777 != recorded.metadata.mode() & 0o7777 {
        moved.push("permission bits");
    }
    if now.metadata.gid() != recorded.metadata.gid() {
        moved.push("group");
    }
    if now.label != recorded.label {
        moved.push("SELinux label");
    } else if cfg!(target_os = "linux") && now.names != recorded.names {
        moved.push("extended attributes");
    }
    // macOS compares what it carries, which leaves out the provenance
    // attribute and the flags only the system sets.
    #[cfg(target_os = "macos")]
    if !now.apple.same_as(&recorded.apple) {
        moved.push("extended attributes, access list or flags");
    }
    match moved.as_slice() {
        [] => Ok(()),
        _ => changed(&format!("the file's {}", moved.join(" and ")), ""),
    }
}

const SELINUX_LABEL: &CStr = c"security.selinux";

/// The attribute a replacement carries: the SELinux label. Setting it needs SELinux or
/// privilege, so debug tests name an unprivileged `user.` stand-in.
fn label_attribute() -> CString {
    #[cfg(debug_assertions)]
    if let Some(name) = std::env::var("RIVET_TEST_LABEL")
        .ok()
        .filter(|name| name.starts_with("user."))
        .and_then(|name| CString::new(name).ok())
    {
        return name;
    }
    SELINUX_LABEL.to_owned()
}

/// The kernel's limit on one attribute's value and on a file's whole name
/// list (`XATTR_SIZE_MAX`, `XATTR_LIST_MAX`): a buffer this long always fits.
const MAX_ATTRIBUTE_BYTES: usize = 64 * 1024;

/// NUL-terminated attribute names; empty where the filesystem has none.
fn attribute_names(file: &File) -> std::io::Result<Vec<u8>> {
    let mut names = vec![0u8; MAX_ATTRIBUTE_BYTES];
    match platform::list_attributes(file.as_raw_fd(), &mut names) {
        Ok(len) => {
            names.truncate(len);
            Ok(names)
        }
        Err(e) if e.raw_os_error() == Some(libc::ENOTSUP) => Ok(vec![]),
        Err(e) => Err(e),
    }
}

/// The label SELinux reports for the held file, or the stored one where
/// SELinux is off; `None` when there is neither.
fn read_label(file: &File, rel: &str) -> Result<Option<Vec<u8>>, Diagnostic> {
    let name = label_attribute();
    let mut label = vec![0u8; MAX_ATTRIBUTE_BYTES];
    let read = fault_errno("label_read")
        .and_then(|()| platform::get_attribute(file.as_raw_fd(), &name, &mut label));
    match read {
        Ok(len) => {
            label.truncate(len);
            Ok(Some(label))
        }
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(platform::NO_ATTRIBUTE | libc::ENOTSUP)
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(Diagnostic::new(
            ErrorCode::PathRejected,
            format!("{rel:?}: its SELinux label cannot be read: {e}"),
        )),
    }
}

/// Give the temporary file the original's label. One that already matches, as
/// it does when the original has its directory's default, is left alone: a
/// confined process may create such a file but not relabel it.
fn apply_label(file: &File, label: Option<&[u8]>, rel: &str) -> Result<(), Diagnostic> {
    let Some(label) = label else {
        return Ok(());
    };
    if read_label(file, rel)?.as_deref() == Some(label) {
        return Ok(());
    }
    let refuse = |why: String| {
        Diagnostic::new(
            ErrorCode::PathRejected,
            format!("{rel:?}: its SELinux label cannot be given to the replacement: {why}"),
        )
    };
    let name = label_attribute();
    fault_errno("label_apply")
        .and_then(|()| platform::set_attribute(file.as_raw_fd(), &name, label))
        .map_err(|e| refuse(e.to_string()))?;
    hook("label_applied")?;
    if read_label(file, rel)?.as_deref() != Some(label) {
        return Err(refuse(
            "the kernel reports another label after setting it".into(),
        ));
    }
    Ok(())
}

fn temp_name(target: &CStr) -> CString {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let name = String::from_utf8_lossy(target.to_bytes());
    CString::new(format!(
        ".{name}.rivet-{}-{nanos}-{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
    .expect("the target name has no NUL")
}

/// The initial pid namespace's inode number, fixed by the kernel
/// (`PROC_PID_INIT_INO`).
const INITIAL_PID_NAMESPACE: &str = "pid:[4026531836]";

/// Whether this process sees every pid on the host. In a child pid
/// namespace, as a sandbox makes, `ESRCH` proves nothing about a process
/// outside it. Unreadable counts as a child. macOS has no pid namespaces.
pub(crate) fn initial_pid_namespace() -> bool {
    if cfg!(target_os = "macos") {
        return true;
    }
    std::fs::read_link("/proc/self/ns/pid")
        .is_ok_and(|ns| ns.as_os_str().as_encoded_bytes() == INITIAL_PID_NAMESPACE.as_bytes())
}

/// Debug-build test hook: `RIVET_TEST_PAUSE=<point>[,<point>...]:<dir>`
/// writes `<dir>/<point>.reached` and waits for `<dir>/<point>.go`.
/// `<point>@<n>` pauses only at this process's n-th call at that point, with
/// `<point>@<n>` in the file names.
pub fn hook(point: &str) -> Result<(), Diagnostic> {
    hook_with(point, &std::process::id().to_string())
}

/// Whether this call is the one a `<point>` or `<point>@<n>` entry selects;
/// counted entries count every call at their point, one counter per table.
fn selected<'a>(
    entries: impl Iterator<Item = &'a str>,
    point: &str,
    calls: &std::sync::Mutex<std::collections::BTreeMap<String, u64>>,
) -> Option<&'a str> {
    let mut counted = vec![];
    for entry in entries {
        match entry.split_once('@') {
            None if entry == point => return Some(entry),
            Some((p, n)) if p == point => {
                counted.extend(n.parse::<u64>().ok().map(|n| (entry, n)));
            }
            _ => {}
        }
    }
    if counted.is_empty() {
        return None;
    }
    let mut calls = calls.lock().unwrap_or_else(|e| e.into_inner());
    let seen = calls.entry(point.to_owned()).or_default();
    *seen += 1;
    let seen = *seen;
    counted
        .into_iter()
        .find(|&(_, n)| n == seen)
        .map(|(entry, _)| entry)
}

/// [`hook`] with the `.reached` file holding `note` instead of this
/// process's id, such as the id of a child it just started.
pub fn hook_with(point: &str, note: &str) -> Result<(), Diagnostic> {
    if !cfg!(debug_assertions) {
        return Ok(());
    }
    static CALLS: std::sync::Mutex<std::collections::BTreeMap<String, u64>> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());
    if let Ok(spec) = std::env::var("RIVET_TEST_PAUSE")
        && let Some((p, dir)) = spec.split_once(':')
        && let Some(point) = selected(p.split(','), point, &CALLS)
    {
        let dir = Path::new(dir);
        let _ = fs::write(dir.join(format!("{point}.reached")), note);
        let deadline = Instant::now() + Duration::from_secs(60);
        while !dir.join(format!("{point}.go")).exists() {
            if Instant::now() > deadline {
                return Err(Diagnostic::new(ErrorCode::Io, "test pause timed out"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    Ok(())
}

/// Debug-build test hook: `RIVET_TEST_FAULT=<point>[,<point>...]` fails
/// those syscalls. `<point>@<n>` fails only this process's n-th call at that
/// point (1-based), for a point an earlier call in the same write passes first.
pub(crate) fn fault(point: &str) -> std::io::Result<()> {
    if !cfg!(debug_assertions) {
        return Ok(());
    }
    static CALLS: std::sync::Mutex<std::collections::BTreeMap<String, u64>> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());
    if let Ok(spec) = std::env::var("RIVET_TEST_FAULT")
        && let Some(entry) = selected(spec.split(',').filter(|e| !e.contains('=')), point, &CALLS)
    {
        return Err(std::io::Error::other(format!("injected {entry} fault")));
    }
    Ok(())
}

/// Debug-build test hook for a syscall whose errno is classified:
/// `RIVET_TEST_FAULT=<point>[@<n>]=<ERRNO>` fails that call with a raw OS
/// error (`EINVAL`, `ENOSYS`, `EXDEV`, `EEXIST`, `EBUSY`, `EACCES`, `ENOENT`,
/// `EPERM` or `ESRCH`), counted as [`fault`] counts. An entry without `=<ERRNO>` is invisible here, and one
/// with it is invisible to [`fault`].
pub(crate) fn fault_errno(point: &str) -> std::io::Result<()> {
    if !cfg!(debug_assertions) {
        return Ok(());
    }
    static CALLS: std::sync::Mutex<std::collections::BTreeMap<String, u64>> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());
    let Ok(spec) = std::env::var("RIVET_TEST_FAULT") else {
        return Ok(());
    };
    let entries: Vec<(&str, &str)> = spec.split(',').filter_map(|e| e.split_once('=')).collect();
    let Some(entry) = selected(entries.iter().map(|&(e, _)| e), point, &CALLS) else {
        return Ok(());
    };
    let errno = entries
        .iter()
        .find(|&&(e, _)| e == entry)
        .map_or("", |&(_, n)| n);
    let code = match errno {
        "EINVAL" => libc::EINVAL,
        "ENOSYS" => libc::ENOSYS,
        "EXDEV" => libc::EXDEV,
        "EEXIST" => libc::EEXIST,
        "EBUSY" => libc::EBUSY,
        "EACCES" => libc::EACCES,
        "ENOENT" => libc::ENOENT,
        "EPERM" => libc::EPERM,
        "ESRCH" => libc::ESRCH,
        _ => {
            return Err(std::io::Error::other(format!(
                "unknown injected errno {errno}"
            )));
        }
    };
    Err(std::io::Error::from_raw_os_error(code))
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WalkEvent {
    pub path: Option<String>,
    pub operation: String,
    pub reason: String,
    pub scope: String,
    pub descendants_unknown: bool,
    pub native_name_hex: Option<String>,
    pub error: Option<Diagnostic>,
}
impl WalkEvent {
    fn snapshot_limit(path: &str) -> Self {
        let mut e = Self::excluded(path, "limit", true, "in_scope");
        e.error = Some(Diagnostic::new(
            ErrorCode::PolicyConflict,
            "snapshot traversal exceeds entry or native-path byte cap",
        ));
        e
    }

    fn strict_diagnostic(&self, globs: &[String]) -> Option<Diagnostic> {
        (self.is_gap(globs)
            || matches!(self.reason.as_str(), "symlink" | "nonregular")
                && self.matches(globs, self.path.as_deref().unwrap_or(""))
            || self.reason == "non_utf8" && self.native_may_match_with(globs, true))
        .then(|| self.diagnostic())
    }

    /// A git path can contain an undecodable component even when the entry no
    /// longer exists in the tree. Keep the last known UTF-8 parent and use the
    /// same native-byte namespace test as working-tree observations.
    pub(crate) fn native_path(path: &[u8]) -> Self {
        let parts: Vec<_> = path.split(|b| *b == b'/').collect();
        let bad = parts
            .iter()
            .position(|p| std::str::from_utf8(p).is_err())
            .expect("unrepresentable git path");
        let parent = parts[..bad]
            .iter()
            .map(|p| std::str::from_utf8(p).expect("valid parent"))
            .collect::<Vec<_>>()
            .join("/");
        let suffix = &path[parent.len() + usize::from(!parent.is_empty())..];
        let mut event = Self::excluded(&parent, "non_utf8", false, "unknown");
        event.native_name_hex = Some(suffix.iter().map(|b| format!("{b:02x}")).collect());
        event
    }

    fn excluded(path: &str, reason: &str, directory: bool, scope: &str) -> Self {
        Self {
            path: Some(path.into()),
            operation: "exclude".into(),
            reason: reason.into(),
            scope: scope.into(),
            descendants_unknown: directory,
            native_name_hex: None,
            error: None,
        }
    }
    fn failed(path: Option<String>, operation: &str, error: std::io::Error, scope: &str) -> Self {
        Self {
            path,
            operation: operation.into(),
            reason: "io".into(),
            scope: scope.into(),
            descendants_unknown: true,
            native_name_hex: None,
            error: Some(io(ErrorCode::Io, operation, error)),
        }
    }

    /// Does this observation leave the given document namespace incomplete?
    /// Re-evaluate relevance, since one union walk can serve several scopes.
    pub fn is_gap(&self, globs: &[String]) -> bool {
        if !matches!(self.scope.as_str(), "in_scope" | "unknown") {
            return false;
        }
        if self.reason == "limit" {
            // A global cutoff can leave any pending prefix unvisited.
            return true;
        }
        if self.native_name_hex.is_some() {
            return self.native_may_match(globs);
        }
        self.path
            .as_deref()
            .is_none_or(|path| self.matches(globs, path))
    }

    fn matches(&self, globs: &[String], path: &str) -> bool {
        globs.iter().any(|g| {
            crate::schema::glob(g, path) || self.descendants_unknown && glob_reachable(g, path)
        })
    }

    /// Policy exclusions that would otherwise be reachable collection inputs.
    pub fn is_excluded(&self, globs: &[String]) -> bool {
        let path = self.path.as_deref().unwrap_or("");
        self.scope == "policy_excluded"
            && path != ".rivet"
            && path.rsplit('/').next() != Some(".git")
            && self.matches(globs, path)
    }

    /// Preserve collection discovery's diagnostics without treating policy
    /// exclusions as coverage gaps.
    pub fn document_diagnostic(&self, globs: &[String]) -> Option<Diagnostic> {
        (self.is_gap(globs) || self.is_excluded(globs)).then(|| self.diagnostic())
    }

    fn diagnostic(&self) -> Diagnostic {
        let path = self.path.as_deref().unwrap_or("");
        let mut d = self.error.clone().unwrap_or_else(|| {
            let message = if let Some(hex) = &self.native_name_hex {
                format!("entry with non-UTF-8 name (hex {hex}) cannot be matched against bindings")
            } else {
                format!(
                    "{} entry is not enumerated by traversal policy",
                    self.reason
                )
            };
            Diagnostic::new(ErrorCode::PathRejected, message)
        });
        if d.path.is_none() {
            d = d.with_path(path);
        }
        d
    }

    /// Whether an undecodable entry in `self.path` could be, or contain, a document
    /// selected by a glob. Matching runs on the native bytes, so a name is never
    /// guessed at through a lossy conversion; an entry of unknown type is both.
    fn native_may_match(&self, globs: &[String]) -> bool {
        self.native_may_match_with(globs, false)
    }

    pub(crate) fn native_may_match_with(&self, globs: &[String], all_files: bool) -> bool {
        fn walk(p: &[&[u8]], s: &[&[u8]], below: bool) -> bool {
            match (p.first(), s.first()) {
                (_, None) if below => !p.is_empty(),
                (_, None) => p.iter().all(|p| *p == b"**"),
                (None, Some(_)) => false,
                (Some(&b"**"), Some(_)) => walk(&p[1..], s, below) || walk(p, &s[1..], below),
                (Some(a), Some(b)) => {
                    crate::schema::glob_segment(a, b) && walk(&p[1..], &s[1..], below)
                }
            }
        }
        let Some(name) = self.native_name_hex.as_deref().and_then(|hex| {
            (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
                .collect::<Option<Vec<u8>>>()
        }) else {
            return true;
        };
        let parent = self.path.as_deref().unwrap_or("");
        let mut path: Vec<&[u8]> = parent
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::as_bytes)
            .collect();
        // A git observation retains the entire suffix after the first native
        // component; a directory observation carries just its entry name.
        path.extend(name.split(|b| *b == b'/'));
        // The event does not say whether a directory-like entry is a real directory
        // or an unfollowed symlink, so a Markdown-named entry is always a candidate.
        let maybe_dir = self.descendants_unknown;
        let maybe_file = all_files || name.ends_with(b".md") || name.ends_with(b".markdown");
        globs.iter().any(|g| {
            let p: Vec<&[u8]> = g.split('/').map(str::as_bytes).collect();
            maybe_file && walk(&p, &path, false) || maybe_dir && walk(&p, &path, true)
        })
    }
}
struct SnapshotWalk<'a> {
    archives: &'a [String],
    max_entries: usize,
    max_path_bytes: usize,
}

#[derive(Default)]
pub struct WalkFaults {
    pub directories: std::collections::BTreeSet<String>,
    pub entries: std::collections::BTreeSet<String>,
    pub types: std::collections::BTreeSet<String>,
}
const SKIPPED_COMPONENTS: [(&str, &str); 3] = [
    (".", "hidden"),
    ("target", "target"),
    ("node_modules", "node_modules"),
];

/// The namespace excluded by every document traversal and literal binding.
pub fn skipped_component(name: &str) -> Option<&'static str> {
    SKIPPED_COMPONENTS.iter().find_map(|(component, reason)| {
        (if *component == "." {
            name.starts_with('.')
        } else {
            name == *component
        })
        .then_some(*reason)
    })
}

/// Report the same exclusions used by traversal, followed by entry-kind exclusions.
pub(crate) fn traversal_exclusions() -> Vec<&'static str> {
    SKIPPED_COMPONENTS
        .iter()
        .filter_map(|(name, _)| skipped_component(name))
        .chain(["symlink", "nonregular", "non_utf8"])
        .collect()
}

/// Whether a glob can reach a file below a directory prefix. This is a
/// conservative prefix automaton: false proves exclusion, true permits descent.
pub fn glob_reachable(pattern: &str, dir: &str) -> bool {
    fn walk(p: &[&str], s: &[&str]) -> bool {
        if s.is_empty() {
            return !p.is_empty();
        }
        match p.first() {
            None => false,
            Some(&"**") => walk(&p[1..], s) || walk(p, &s[1..]),
            Some(segment) => crate::schema::glob(segment, s[0]) && walk(&p[1..], &s[1..]),
        }
    }
    let p: Vec<_> = pattern.split('/').collect();
    let s: Vec<_> = dir.split('/').filter(|s| !s.is_empty()).collect();
    walk(&p, &s)
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    #[test]
    fn a_reused_inode_number_is_another_file_once_nothing_held_the_first() {
        let root = crate::test_support::scratch("reused-inode");
        let file = File::create(root.join("made")).unwrap();
        let made = stat_held(&file).unwrap();
        let dir = File::open(&root).unwrap();
        let reused = |change: fn(&mut libc::stat)| {
            let mut st = made;
            change(&mut st);
            st
        };
        for other in [
            reused(|st| st.st_ctime -= 1),
            reused(|st| st.st_ctime_nsec ^= 1),
        ] {
            assert!(same_inode(&made, &other));
            assert!(!same_unheld_file(&made, &other));
            let own = |st: &libc::stat| same_unheld_file(st, &other);
            let refused = remove_own(dir.as_raw_fd(), c"made", own, 0).unwrap_err();
            assert_eq!(refused.to_string(), "made was replaced");
            assert!(root.join("made").exists());
        }
        let own = |st: &libc::stat| same_unheld_file(st, &made);
        remove_own(dir.as_raw_fd(), c"made", own, 0).unwrap();
        assert!(!root.join("made").exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod birth_time_tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn birth_time_rejects_absent_invalid_and_overflowing_fields() {
        let mut stat = BirthStat {
            mask: STATX_BTIME,
            before_birth: [0; 76],
            seconds: 1,
            nanoseconds: 2,
            after_birth: [0; 164],
        };
        assert_eq!(stat.nanos().unwrap(), 1_000_000_002);
        for (mask, seconds, nanoseconds) in [
            (0, 1, 2),
            (STATX_BTIME, -1, 0),
            (STATX_BTIME, 1, 1_000_000_000),
            (STATX_BTIME, i64::MAX, 0),
            (
                STATX_BTIME,
                (u64::MAX / 1_000_000_000) as i64,
                (u64::MAX % 1_000_000_000 + 1) as u32,
            ),
        ] {
            stat.mask = mask;
            stat.seconds = seconds;
            stat.nanoseconds = nanoseconds;
            assert_eq!(
                stat.nanos().unwrap_err().kind(),
                std::io::ErrorKind::Unsupported
            );
        }
    }

    #[test]
    fn birth_time_uses_the_held_inode_after_rename_replacement_and_unlink() {
        let root = crate::test_support::scratch("statx-held");
        let path = root.join("held.md");
        let moved = root.join("moved.md");
        fs::write(&path, b"held bytes").unwrap();
        let held = File::open(&path).unwrap();
        let expected = crate::test_support::birth_time_ns(&path);
        assert_eq!(birth_time_ns(held.as_raw_fd()).unwrap(), expected);
        fs::rename(&path, &moved).unwrap();
        fs::write(&path, b"replacement bytes").unwrap();
        assert_eq!(birth_time_ns(held.as_raw_fd()).unwrap(), expected);
        fs::remove_file(&moved).unwrap();
        assert_eq!(birth_time_ns(held.as_raw_fd()).unwrap(), expected);
        assert_eq!(fs::read(&path).unwrap(), b"replacement bytes");
        let dir = File::open(&root).unwrap();
        assert_eq!(
            birth_time_ns(dir.as_raw_fd()).unwrap(),
            crate::test_support::birth_time_ns(&root)
        );
        assert_eq!(
            birth_time_ns(-1).unwrap_err().raw_os_error(),
            Some(libc::EBADF)
        );
    }

    #[test]
    #[cfg(target_env = "gnu")]
    fn birth_time_layout_matches_the_libc_kernel_buffer() {
        assert_eq!(STATX_BTIME, libc::STATX_BTIME);
        assert_eq!(
            std::mem::size_of::<BirthStat>(),
            std::mem::size_of::<libc::statx>()
        );
        assert_eq!(
            std::mem::align_of::<BirthStat>(),
            std::mem::align_of::<libc::statx>()
        );
        assert_eq!(
            std::mem::offset_of!(BirthStat, seconds),
            std::mem::offset_of!(libc::statx, stx_btime)
        );
        assert_eq!(
            std::mem::offset_of!(BirthStat, nanoseconds),
            std::mem::offset_of!(libc::statx, stx_btime)
                + std::mem::offset_of!(libc::statx_timestamp, tv_nsec)
        );
    }
}
#[cfg(test)]
mod read_tests {
    use super::*;

    #[test]
    fn backwards_log_reads_and_truncation_match_complete_prefix_at_every_boundary() {
        let root = crate::test_support::scratch("reverse-log");
        let path = root.join("log");
        for content in [
            b"".as_slice(),
            b"partial",
            b"\n",
            b"abc\n",
            b"abc\nxyz\n",
            b"a\n\nbc\ndef\npartial",
            b"a\n\nbc\ndef\n",
        ] {
            fs::write(&path, content).unwrap();
            let file = File::open(&path).unwrap();
            let keep = content
                .iter()
                .rposition(|b| *b == b'\n')
                .map_or(0, |i| i + 1);
            let expected: Vec<_> = content[..keep]
                .split(|b| *b == b'\n')
                .filter(|l| !l.is_empty())
                .rev()
                .map(<[u8]>::to_vec)
                .collect();
            for chunk in 1..=8 {
                let mut lines = vec![];
                visit_log_reverse(&file, content.len() as u64, chunk, 3, |line| {
                    if !line.is_empty() {
                        lines.push(line.to_vec());
                    }
                    true
                })
                .unwrap();
                assert_eq!(lines, expected, "content={content:?}, chunk={chunk}");
                assert_eq!(
                    log_complete_len(&file, content.len() as u64, chunk).unwrap(),
                    keep as u64
                );
                assert_eq!(fs::read(&path).unwrap(), content);
            }
        }
        // A suffix may exceed the line cap, since it is discarded, not parsed.
        let content = format!("abc\n{}", "x".repeat(16000));
        fs::write(&path, &content).unwrap();
        let file = File::open(&path).unwrap();
        let mut lines = vec![];
        visit_log_reverse(&file, content.len() as u64, 7, 3, |line| {
            lines.push(line.to_vec());
            true
        })
        .unwrap();
        assert_eq!(lines, [b"abc".to_vec()]);
        assert_eq!(log_complete_len(&file, content.len() as u64, 7).unwrap(), 4);
        fs::write(&path, b"abcd\nok\n").unwrap();
        let file = File::open(&path).unwrap();
        assert!(matches!(
            visit_log_reverse(&file, 8, 2, 3, |_| true),
            Err(ReadFailure::TooLarge)
        ));
        // Finding the selected terminal permits stopping before an older long line.
        let mut seen = vec![];
        visit_log_reverse(&file, 8, 2, 3, |line| {
            seen.push(line.to_vec());
            false
        })
        .unwrap();
        assert_eq!(seen, [b"ok".to_vec()]);
        assert_eq!(fs::read(&path).unwrap(), b"abcd\nok\n");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn log_readers_and_metadata_refuse_special_files_without_writing() {
        let root = crate::test_support::scratch("log-special");
        let p = Project::init(&root).unwrap();
        assert_eq!(p.log_size("missing").unwrap(), 0);
        assert!(p.log_read("missing").unwrap().is_empty());
        p.log_visit_reverse("missing", |_| panic!("missing log has no lines"))
            .unwrap();
        let path = root.join(".rivet/log");
        let target = root.join("target");
        fs::write(&target, b"keep\n").unwrap();
        for kind in ["symlink", "directory", "fifo"] {
            match kind {
                "symlink" => std::os::unix::fs::symlink(&target, &path).unwrap(),
                "directory" => fs::create_dir(&path).unwrap(),
                _ => {
                    let name = CString::new(path.as_os_str().as_bytes()).unwrap();
                    // SAFETY: a terminated synthetic fixture path.
                    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
                }
            }
            assert!(p.log_size("log").is_err(), "{kind}");
            assert!(p.log_read("log").is_err(), "{kind}");
            assert!(
                p.log_visit_reverse("log", |_| panic!("special file read"))
                    .is_err(),
                "{kind}"
            );
            assert_eq!(fs::read(&target).unwrap(), b"keep\n");
            if kind == "directory" {
                fs::remove_dir(&path).unwrap();
            } else {
                fs::remove_file(&path).unwrap();
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn capped_reads_keep_boundaries_permissions_and_refuse_special_files() {
        let root = crate::test_support::scratch("capped-read");
        let p = Project::init(&root).unwrap();
        let path = root.join("bytes");
        let fd = p.root_fd();
        let name = CString::new("bytes").unwrap();
        for (content, cap, ok) in [
            (b"".as_slice(), 0, true),
            (b"abc", 3, true),
            (b"abcd", 3, false),
            (b"a", 0, false),
        ] {
            fs::write(&path, content).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
            let result = read_regular(open_read(fd, &name).unwrap(), cap);
            if ok {
                let (bytes, meta) = result.unwrap();
                assert_eq!(bytes, content);
                assert_eq!(meta.permissions().mode() & 0o777, 0o640);
            } else {
                assert!(matches!(result, Err(ReadFailure::TooLarge)));
            }
            assert_eq!(fs::read(&path).unwrap(), content);
        }
        std::os::unix::fs::symlink(&path, root.join("link")).unwrap();
        assert_eq!(
            open_read(fd, &CString::new("link").unwrap())
                .unwrap_err()
                .raw_os_error(),
            Some(libc::ELOOP)
        );
        fs::create_dir(root.join("directory")).unwrap();
        assert!(matches!(
            read_regular(
                open_read(fd, &CString::new("directory").unwrap()).unwrap(),
                8
            ),
            Err(ReadFailure::NotRegular)
        ));
        let fifo = CString::new(root.join("fifo").as_os_str().as_bytes()).unwrap();
        // SAFETY: a terminated path inside this test fixture.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(matches!(
            read_regular(open_read(fd, &CString::new("fifo").unwrap()).unwrap(), 8),
            Err(ReadFailure::NotRegular)
        ));
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod snapshot_walk_tests {
    use super::*;

    #[test]
    // The archive entry's name is on disk and not UTF-8.
    #[cfg_attr(
        not(target_os = "linux"),
        ignore = "APFS refuses names that are not UTF-8"
    )]
    fn native_archive_relevance_uses_the_entry_not_its_parent_directory() {
        use std::os::unix::ffi::OsStringExt;
        let root = crate::test_support::scratch("snapshot-native-child");
        fs::create_dir_all(root.join("archive/month")).unwrap();
        fs::create_dir(root.join(".rivet")).unwrap();
        fs::write(root.join("archive/a.md"), "# A\n").unwrap();
        fs::write(
            root.join(std::ffi::OsString::from_vec(
                b"archive/month/\xff.txt".to_vec(),
            )),
            "helper",
        )
        .unwrap();
        let project = open_root(&root).unwrap();
        let globs = vec!["archive/**/*.md".into(), "archive/*".into()];
        let archives = vec!["archive/*".into()];
        let (files, errors) = project.snapshot_files(&globs, &archives);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(files, vec!["archive/a.md"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn snapshot_entry_and_native_path_budgets_refuse_incomplete_results() {
        let root = crate::test_support::scratch("snapshot-walk-budget");
        fs::create_dir(root.join("archive")).unwrap();
        fs::write(root.join("archive/a.md"), "").unwrap();
        fs::write(root.join("archive/b.md"), "").unwrap();
        fs::create_dir(root.join(".rivet")).unwrap();
        let project = open_root(&root).unwrap();
        let globs = vec!["archive/**/*".into()];
        let (files, errors) =
            project.snapshot_files_with(&globs, &globs, &WalkFaults::default(), 100, 1024);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(files.len(), 2);
        for (entries, bytes) in [(2, 1024), (100, 18)] {
            let (_, errors) =
                project.snapshot_files_with(&globs, &globs, &WalkFaults::default(), entries, bytes);
            assert!(
                errors
                    .iter()
                    .any(|e| e.code == ErrorCode::PolicyConflict && e.message.contains("cap")),
                "{errors:?}"
            );
        }
        // Unselected empty files still count before retaining observations.
        fs::write(root.join("archive/helper.txt"), "").unwrap();
        let narrow = vec!["archive/*.md".into()];
        let (_, errors) =
            project.snapshot_files_with(&narrow, &narrow, &WalkFaults::default(), 4, 1024);
        assert!(errors.iter().any(|e| e.code == ErrorCode::PolicyConflict));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn snapshot_archive_directory_failures_refuse_even_as_root() {
        let root = crate::test_support::scratch("snapshot-walk-fault");
        fs::create_dir_all(root.join("archive/subtree")).unwrap();
        fs::create_dir(root.join(".rivet")).unwrap();
        let project = open_root(&root).unwrap();
        let globs = vec!["archive/**/*.md".into()];
        let faults = WalkFaults {
            directories: ["archive/subtree".into()].into(),
            ..Default::default()
        };
        let (_, errors) = project.snapshot_files_with(&globs, &globs, &faults, 100, 1024);
        assert!(
            errors.iter().any(|e| e.code == ErrorCode::PolicyConflict
                && e.path.as_deref() == Some("archive/subtree")),
            "{errors:?}"
        );
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod hook_selection_tests {
    use super::*;

    #[test]
    fn counted_entries_select_each_requested_call_and_plain_entries_every_call() {
        let calls = std::sync::Mutex::new(std::collections::BTreeMap::new());
        let spec = "x@1,x@3,y";
        let picked: Vec<_> = (0..4)
            .map(|_| selected(spec.split(','), "x", &calls))
            .collect();
        assert_eq!(picked, [Some("x@1"), None, Some("x@3"), None]);
        assert_eq!(selected(spec.split(','), "y", &calls), Some("y"));
        assert_eq!(selected(spec.split(','), "y", &calls), Some("y"));
        assert_eq!(selected(spec.split(','), "z", &calls), None);
    }
}
