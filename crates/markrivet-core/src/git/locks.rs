use super::{Fence, open_dir_at, stat_at};
use crate::Diagnostic;
use crate::contract::{ErrorCode, LockClearReason};
use crate::fs::Project;
use crate::platform;
use serde::{Deserialize, Serialize};
use std::ffi::{CStr, CString, OsStr};
use std::fs::File;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
#[cfg(all(test, target_os = "linux"))]
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// ---------------------------------------------------------------------------
// Git lock files.
//
// Automatic clearing requires evidence that Rivet's own git child left it.
// Explicit unowned clearing also requires the operator to assert quiescence.
// `next-index-<pid>.lock` carries the PID of the git that took it, so once
// that recorded child is dead the file is removed automatically. `index.lock`, `HEAD.lock` and the recorded branch's
// lock carry no owner: they are reported with their identity and removed
// only by an explicit `clear_lock` that repeats it. Anything else is
// reported and left for the person.

/// The git child a pending record names. `pid` is `None` when git never ran.
#[derive(Debug, Clone)]
pub struct GitChild {
    pub pid: Option<u32>,
    pub spawned: SystemTime,
    pub identity: Option<ProcessIdentity>,
}

/// Process identity, stable across exec but distinct across PID reuse.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessIdentity {
    pub boot_id: String,
    /// [`platform::ProcessState::start`], whose unit depends on the platform: a
    /// record is recovered on the machine that wrote it.
    pub start_time: u64,
}

impl ProcessIdentity {
    pub fn read(pid: u32) -> Option<Self> {
        crate::fs::fault("child_identity").ok()?;
        Some(Self {
            boot_id: platform::boot_id()?,
            start_time: platform::process_state(pid)?.start,
        })
    }
}

impl GitChild {
    /// Missing identity or unreadable proc data is not evidence of death.
    /// Legacy records retain the PID existence and zombie checks.
    pub fn dead(&self) -> bool {
        let Some(pid) = self.pid else {
            return true;
        };
        if let Some(recorded) = &self.identity {
            if let Some(boot) = platform::boot_id()
                && recorded.boot_id != boot
            {
                return true;
            }
            if let Some(current) = ProcessIdentity::read(pid)
                && *recorded != current
            {
                return true;
            }
        }
        // SAFETY: signal 0 only checks for existence.
        if unsafe { libc::kill(pid as libc::pid_t, 0) } != 0 {
            return std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        }
        // A zombie no longer holds anything.
        platform::process_state(pid).is_some_and(|s| s.zombie)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LockKind {
    /// `.git/index.lock`
    Index,
    /// `.git/HEAD.lock`
    Head,
    /// The recorded branch's lock under `.git/refs/heads/`.
    Branch,
    /// `.git/next-index-<pid>.lock`
    NextIndex,
    /// Any other lock file in `.git/` or under `.git/refs/`.
    Other,
}

/// A `.lock` file in `.git/` or anywhere under `.git/refs/`.
#[derive(Debug, Clone, Serialize)]
pub struct LockFile {
    /// Strong fence identity is internal evidence; the clear protocol still
    /// repeats the listed inode/mtime identity.
    #[serde(skip)]
    pub(crate) fence: Option<Fence>,
    pub file: String,
    pub kind: LockKind,
    /// `<dev>:<ino>:<mtime ns>`, which a `clear_lock` request repeats.
    pub identity: String,
    /// Modification time, in milliseconds since the epoch.
    pub mtime: u64,
    /// Size in bytes, required by an unowned clear request.
    pub size: u64,
    pub regular: bool,
    /// The PID a `next-index-<pid>.lock` names.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(skip)]
    pub modified: SystemTime,
}

impl LockFile {
    /// One of the three locks that stop a commit on the recorded branch.
    pub fn blocking(&self) -> bool {
        matches!(
            self.kind,
            LockKind::Index | LockKind::Head | LockKind::Branch
        )
    }
}

/// A lock file Rivet leaves in place: `repair_required: stale_git_lock`,
/// naming the file, with the evidence behind the decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StaleLock {
    pub reason: &'static str,
    pub file: String,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    /// What the veto found, when it fired.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub veto: Option<String>,
}

fn stale(file: impl Into<String>, detail: impl Into<String>) -> StaleLock {
    StaleLock {
        reason: "stale_git_lock",
        file: file.into(),
        detail: detail.into(),
        identity: None,
        veto: None,
    }
}

impl StaleLock {
    fn of(lock: &LockFile, detail: impl Into<String>) -> StaleLock {
        StaleLock {
            identity: Some(lock.identity.clone()),
            ..stale(&lock.file, detail)
        }
    }
}

fn mtime(st: &libc::stat) -> SystemTime {
    UNIX_EPOCH + Duration::new(st.st_mtime as u64, st.st_mtime_nsec as u32)
}

/// How long a process is looked at again, from the first look that finds it
/// exiting, before the scan gives up on it. A process exiting under disk load
/// stays flagged for some tenths of a second.
#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
const EXIT_LIMIT: Duration = Duration::from_secs(2);

/// The wait before the second look; each later wait doubles, up to
/// [`LOOK_GAP_MAX`].
#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
const LOOK_GAP: Duration = Duration::from_millis(1);
#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
const LOOK_GAP_MAX: Duration = Duration::from_millis(50);

/// The flag in field 9 of `/proc/<pid>/stat` the kernel sets as a thread
/// starts to exit, before it releases its memory and descriptors.
#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
const PF_EXITING: u64 = 0x4;

/// Why a lock might still belong to a live process, with the reason a refusal
/// reports: some process holds it open, or a git process works in the
/// repository. A lock git prepared and closed (`update-ref
/// --stdin` before `commit`) is caught by the second rule, which passes over a
/// [`batch_reader`].
///
/// A process is a git when `exe` or `argv[0]` names `git` or `git-*`, so one
/// renamed while it runs still counts. Passed over: a process that has exited;
/// a descriptor directory the kernel denies with `EACCES`, or that `hidepid`
/// closes ([`closed_by_hidepid`]); a descriptor closed since it was listed; a
/// descriptor the kernel will not follow (`EACCES`) in a process whose `exe`
/// it refuses the same way; and a refused `exe`, which leaves `argv[0]` to
/// say whether the process is a git. Every other inspection error vetoes
/// removal, and so does a process still [exiting](After::Again)
/// [`EXIT_LIMIT`] after it was first seen exiting.
///
/// Where a git works is asked by directory identity, never by path
/// ([`Repository`]).
///
/// Only `/proc/<pid>` is inspected, never another thread's directory.
fn in_use(project: &Project, key: (u64, u64)) -> Option<(LockClearReason, String)> {
    if !platform::INSPECTS_PROCESSES {
        return Some((
            LockClearReason::ProcessUnknown,
            "this platform does not show which process holds a lock".into(),
        ));
    }
    #[cfg(target_os = "macos")]
    return mac_scan::in_use(project, key);
    #[cfg(target_os = "linux")]
    linux_in_use(project, key)
}

/// The device and inode of a repository's root and of its `.git`. A git works in
/// the repository when a place it names has one of the two among its ancestors.
/// Paths cannot say so: one directory has several, through a bind mount, a macOS
/// firmlink or another case, and one path is another directory in another mount
/// namespace. `.git` counts by itself because it can be mounted by itself.
struct Repository([(u64, u64); 2]);

impl Repository {
    fn of(project: &Project) -> std::io::Result<Self> {
        let key = |name: &CStr| {
            stat_at(project.root_fd(), name).map(|st| (platform::device(&st), st.st_ino))
        };
        Ok(Self([key(c".")?, key(c".git")?]))
    }

    fn is(&self, dir: &std::fs::Metadata) -> bool {
        use std::os::unix::fs::MetadataExt;
        self.0.contains(&(dir.dev(), dir.ino()))
    }
}

#[cfg(target_os = "linux")]
fn linux_in_use(project: &Project, key: (u64, u64)) -> Option<(LockClearReason, String)> {
    let inspect = || -> std::io::Result<Option<(LockClearReason, String)>> {
        crate::fs::fault("lock_proc_self_fd")?;
        let repository = Repository::of(project)?;
        crate::fs::fault("lock_proc_list")?;
        let procs = std::fs::read_dir("/proc")?;
        for proc_entry in procs {
            crate::fs::fault("lock_proc_entry")?;
            let proc_entry = crate::fs::fault_errno("lock_proc_entry").and(proc_entry)?;
            let Some(pid) = proc_entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            if let Some(found) = inspect_process(&proc_entry.path(), pid, &repository, key)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    };
    inspect().unwrap_or_else(|error| {
        Some((
            LockClearReason::ProcessUnknown,
            format!("cannot inspect /proc for lock use: {error}"),
        ))
    })
}

/// What one look at a process saw.
#[cfg(target_os = "linux")]
enum Look {
    /// A reason to keep the lock.
    Found(LockClearReason, String),
    /// Nothing, which counts only if [`after_look`] says so.
    Nothing,
    /// `hidepid` closes the whole process, `stat` included.
    Closed,
}

/// Look at one process until a look counts. A veto found is always reported.
/// Finding nothing, or failing, counts only when the leader's `stat`, read
/// afterwards, shows it is not exiting: an exiting process answers some reads
/// with `EACCES`, and its threads can still hold what the leader no longer
/// shows.
#[cfg(target_os = "linux")]
fn inspect_process(
    dir: &std::path::Path,
    pid: u32,
    repository: &Repository,
    key: (u64, u64),
) -> std::io::Result<Option<(LockClearReason, String)>> {
    let mut exiting: Option<Instant> = None;
    let mut gap = LOOK_GAP;
    loop {
        scan_pause("lock_proc_look", pid)?;
        let looked = match look(dir, pid, repository, key) {
            Ok(Look::Found(reason, why)) => return Ok(Some((reason, why))),
            Ok(Look::Closed) => return Ok(None),
            Ok(Look::Nothing) => Ok(None),
            Err(error) => Err(error),
        };
        let stat =
            scan_fault("lock_proc_after", pid).and_then(|()| std::fs::read(dir.join("stat")));
        match after_look(stat).map_err(|e| unread(e, pid, "stat"))? {
            After::Counts => return looked,
            After::Gone => return Ok(None),
            After::Again { ended } => {
                let waited = exiting.get_or_insert_with(Instant::now).elapsed();
                let Some(left) = EXIT_LIMIT.checked_sub(waited).filter(|l| !l.is_zero()) else {
                    return Err(std::io::Error::other(if ended {
                        format!("process {pid}: its main thread has exited while other threads run")
                    } else {
                        format!("process {pid} is still exiting")
                    }));
                };
                std::thread::sleep(gap.min(left));
                gap = (gap * 2).min(LOOK_GAP_MAX);
            }
        }
    }
}

/// One look at `/proc/<pid>`: its descriptors, then whether it is a git
/// working in the repository.
#[cfg(target_os = "linux")]
fn look(
    dir: &std::path::Path,
    pid: u32,
    repository: &Repository,
    key: (u64, u64),
) -> std::io::Result<Look> {
    use std::os::unix::fs::MetadataExt;
    crate::fs::fault("lock_proc_fds")?;
    let fds = match crate::fs::fault_errno("lock_proc_fds")
        .and_then(|()| std::fs::read_dir(dir.join("fd")))
    {
        Ok(fds) => fds,
        Err(error) => match error.raw_os_error() {
            Some(libc::EACCES | libc::ENOENT | libc::ESRCH) => return Ok(Look::Nothing),
            Some(libc::EPERM) if closed_by_hidepid(dir) => return Ok(Look::Closed),
            _ => return Err(unread(error, pid, "fd")),
        },
    };
    // Whether the kernel refuses `exe` too, asked once.
    let mut refused = None;
    for fd in fds {
        crate::fs::fault("lock_proc_fd_entry")?;
        let fd = match crate::fs::fault_errno("lock_proc_fd_entry").and(fd) {
            Ok(fd) => fd,
            Err(error) if error.raw_os_error() == Some(libc::ENOENT) => return Ok(Look::Nothing),
            Err(error) => return Err(unread(error, pid, "fd")),
        };
        let name = fd.file_name();
        let name = name.to_string_lossy();
        match scan_fd_fault(pid, &name).and_then(|()| std::fs::metadata(fd.path())) {
            Ok(m) if (m.dev(), m.ino()) == key => {
                return Ok(Look::Found(
                    LockClearReason::LockInUse,
                    format!("held open by process {pid}"),
                ));
            }
            Ok(_) => {}
            Err(error) if departed(&error) => {}
            Err(error)
                if error.raw_os_error() == Some(libc::EACCES)
                    && *refused.get_or_insert_with(|| {
                        read_exe(dir, pid).is_err_and(|e| e.raw_os_error() == Some(libc::EACCES))
                    }) => {}
            Err(error) => return Err(unread(error, pid, &format!("fd {name}"))),
        }
    }
    let exe = match read_exe(dir, pid) {
        Ok(exe) => Some(exe),
        Err(error) if error.raw_os_error() == Some(libc::EACCES) => None,
        Err(error) if departed(&error) => return Ok(Look::Nothing),
        Err(error) => return Err(unread(error, pid, "exe")),
    };
    if !exe.as_deref().is_some_and(runs_git) && !argv0_is_git(dir, pid)? {
        return Ok(Look::Nothing);
    }
    if targets(dir, pid, repository)? && !batch_reader(dir, pid, exe.as_deref()) {
        return Ok(Look::Found(
            LockClearReason::LiveGitProcess,
            format!("git process {pid} is running in this repository"),
        ));
    }
    Ok(Look::Nothing)
}

#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
fn read_exe(dir: &std::path::Path, pid: u32) -> std::io::Result<std::path::PathBuf> {
    scan_fault("lock_proc_exe", pid).and_then(|()| std::fs::read_link(dir.join("exe")))
}

/// Whether a read failed only because what it read has exited.
#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
fn departed(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ESRCH))
}

/// An inspection error, naming the process and what could not be read.
#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
fn unread(error: std::io::Error, pid: u32, what: &str) -> std::io::Error {
    std::io::Error::new(error.kind(), format!("process {pid} {what}: {error}"))
}

/// Debug-build test hook for one process of the scan:
/// `RIVET_TEST_FAULT=<point>.<pid>=<ERRNO>`.
#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
fn scan_fault(point: &str, pid: u32) -> std::io::Result<()> {
    if !cfg!(debug_assertions) {
        return Ok(());
    }
    crate::fs::fault_errno(&format!("{point}.{pid}"))
}

/// [`scan_fault`] for one descriptor:
/// `RIVET_TEST_FAULT=lock_proc_fd_stat.<pid>.<fd>=<ERRNO>`.
#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
fn scan_fd_fault(pid: u32, fd: &str) -> std::io::Result<()> {
    if !cfg!(debug_assertions) {
        return Ok(());
    }
    crate::fs::fault_errno(&format!("lock_proc_fd_stat.{pid}.{fd}"))
}

/// Debug-build pause for one process of the scan:
/// `RIVET_TEST_PAUSE=<point>.<pid>:<dir>`.
#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
fn scan_pause(point: &str, pid: u32) -> std::io::Result<()> {
    if !cfg!(debug_assertions) {
        return Ok(());
    }
    crate::fs::hook(&format!("{point}.{pid}")).map_err(|e| std::io::Error::other(e.message))
}

/// The state, flags and thread count of a `/proc/<pid>/stat` line, when all
/// three can be read and the state is one the kernel documents.
#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
fn parse_stat(line: &[u8]) -> Option<(char, u64, u64)> {
    let line = String::from_utf8_lossy(line);
    // comm (field 2) can contain spaces and closing parentheses; the fields
    // after it start at 3. flags is 9 and num_threads 20.
    let (_, rest) = line.rsplit_once(") ")?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let mut state = fields.first()?.chars();
    let state = match (state.next(), state.next()) {
        (Some(state), None) if "RSDTtIPZX".contains(state) => state,
        _ => return None,
    };
    let flags = fields.get(6)?.parse().ok()?;
    let threads = fields.get(17)?.parse().ok()?;
    Some((state, flags, threads))
}

/// What a look that found nothing is worth, by the leader's `stat` after it.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
enum After {
    /// The leader is not exiting: the look counts.
    Counts,
    /// The process has gone, or its main thread ended with no other thread.
    Gone,
    /// Exiting, or ended while other threads run: look again.
    Again { ended: bool },
}

/// Judge a look by the leader's `stat`. The thread count tells a process that
/// has ended from one whose main thread alone has: it is one read of the
/// kernel's count, which includes a new thread before its creator goes on,
/// where a walk of `task/` can miss a thread that hands over to another. An
/// unreadable or unparsable `stat` is an error.
#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
fn after_look(stat: std::io::Result<Vec<u8>>) -> std::io::Result<After> {
    let line = match stat {
        Ok(line) => line,
        Err(error) if departed(&error) => return Ok(After::Gone),
        Err(error) => return Err(error),
    };
    let Some((state, flags, threads)) = parse_stat(&line) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "unparsable stat",
        ));
    };
    let ended = matches!(state, 'Z' | 'X');
    Ok(if ended && threads == 1 {
        After::Gone
    } else if !ended && flags & PF_EXITING == 0 {
        After::Counts
    } else {
        After::Again { ended }
    })
}

/// Whether a program's file name is `git` or `git-*`.
fn git_name(name: &[u8]) -> bool {
    name == b"git" || name.starts_with(b"git-")
}

/// Whether a `/proc/<pid>/exe` link names git. The kernel appends
/// ` (deleted)` to the link once the binary is removed or replaced, as an
/// upgrade does under a running git.
fn runs_git(exe: &std::path::Path) -> bool {
    exe.file_name().is_some_and(|name| {
        let name = name.as_bytes();
        git_name(name.strip_suffix(b" (deleted)").unwrap_or(name))
    })
}

/// Whether an `argv[0]` names git.
fn names_git(argv0: &[u8]) -> bool {
    std::path::Path::new(OsStr::from_bytes(argv0))
        .file_name()
        .is_some_and(|name| git_name(name.as_bytes()))
}

/// Whether the command line of the process at `/proc/<pid>` names git, which
/// it still does after the binary is renamed under it.
#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
fn argv0_is_git(dir: &std::path::Path, pid: u32) -> std::io::Result<bool> {
    let cmdline =
        scan_fault("lock_proc_argv0", pid).and_then(|()| std::fs::read(dir.join("cmdline")));
    match cmdline {
        Ok(line) => Ok(line.split(|b| *b == 0).next().is_some_and(names_git)),
        Err(error) if departed(&error) => Ok(false),
        Err(error) => Err(unread(error, pid, "cmdline")),
    }
}

/// Whether an `EPERM` below `/proc/<pid>` is `hidepid` refusing that whole
/// directory: the procfs is mounted `noaccess`, and `stat`, which an ordinary
/// procfs lets anyone open, is refused the same way. The errno alone does not
/// say where it came from.
#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
fn closed_by_hidepid(dir: &std::path::Path) -> bool {
    proc_is_noaccess()
        && crate::fs::fault_errno("lock_proc_pid_stat")
            .and_then(|()| File::open(dir.join("stat")))
            .is_err_and(|e| e.raw_os_error() == Some(libc::EPERM))
}

#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
fn proc_is_noaccess() -> bool {
    use std::os::unix::fs::MetadataExt;
    // The test hook stands in for a `noaccess` mount.
    if crate::fs::fault("lock_proc_hidepid").is_err() {
        return true;
    }
    let Ok(dev) = std::fs::metadata("/proc").map(|m| m.dev()) else {
        return false;
    };
    // `dev_t` is as wide as `MetadataExt::dev` only on Linux, which alone has a procfs.
    let device = format!("{}:{}", libc::major(dev as _), libc::minor(dev as _));
    std::fs::read_to_string("/proc/self/mountinfo")
        .is_ok_and(|table| noaccess_mount(&table, &device))
}

/// Whether `table`, in mountinfo form, mounts a procfs on `device` at `/proc`
/// with `hidepid=noaccess` (`1` by number).
#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
fn noaccess_mount(table: &str, device: &str) -> bool {
    table.lines().any(|line| {
        let Some((mount, filesystem)) = line.split_once(" - ") else {
            return false;
        };
        // id, parent, major:minor, root, mount point, ...
        let mut mount = mount.split(' ').skip(2);
        // filesystem type, source, superblock options
        let mut filesystem = filesystem.split(' ');
        mount.next() == Some(device)
            && mount.nth(1) == Some("/proc")
            && filesystem.next() == Some("proc")
            && filesystem.nth(1).is_some_and(|options| {
                options
                    .split(',')
                    .any(|o| o == "hidepid=noaccess" || o == "hidepid=1")
            })
    })
}

/// A git process that only serves objects, so cannot hold one of the guarded
/// locks: `git cat-file` in a batch mode with nothing unlisted on its command
/// line, no `GIT_CONFIG*` variable, one thread, and no child process now or
/// before. A fact that cannot be read means it is not one. Nor is a removed,
/// replaced or renamed binary: `exe` is the link as read, suffix and all, and
/// is `None` when the kernel refuses it.
#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
fn batch_reader(dir: &std::path::Path, pid: u32, exe: Option<&std::path::Path>) -> bool {
    let read = |file: &str, point: &str| {
        crate::fs::fault(point).and_then(|()| std::fs::read(dir.join(file)))
    };
    if exe.and_then(std::path::Path::file_name) != Some(OsStr::new("git")) {
        return false;
    }
    let (Ok(cmdline), Ok(environ)) = (
        read("cmdline", "lock_proc_cmdline"),
        read("environ", "lock_proc_environ"),
    ) else {
        return false;
    };
    let Some(cmdline) = cmdline.strip_suffix(b"\0") else {
        return false;
    };
    reads_batches_only(&cmdline.split(|b| *b == 0).collect::<Vec<_>>())
        && !injects_config(&environ)
        && never_had_a_child(dir, pid).unwrap_or(false)
}

/// Whether a command line is `git cat-file` serving batches, by an allow-list:
/// an alias, `-c`, a filter or any option not named here is not.
#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
fn reads_batches_only(argv: &[&[u8]]) -> bool {
    let mut args = argv.iter().copied();
    // Git runs `git-<name>` as that command, whatever follows.
    let program = args
        .next()
        .and_then(|a| std::path::Path::new(OsStr::from_bytes(a)).file_name());
    if program != Some(OsStr::new("git")) {
        return false;
    }
    loop {
        let Some(arg) = args.next() else {
            return false;
        };
        match arg {
            b"cat-file" => break,
            b"--no-pager"
            | b"--no-optional-locks"
            | b"--no-replace-objects"
            | b"--literal-pathspecs" => {}
            b"-C" | b"--git-dir" | b"--work-tree" => {
                if args.next().is_none() {
                    return false;
                }
            }
            _ if arg.starts_with(b"--git-dir=") || arg.starts_with(b"--work-tree=") => {}
            _ => return false,
        }
    }
    let mut batch = false;
    for arg in args {
        let (name, valued) = match arg.iter().position(|b| *b == b'=') {
            Some(i) => (&arg[..i], true),
            None => (arg, false),
        };
        match name {
            b"--batch" | b"--batch-check" | b"--batch-command" => batch = true,
            b"--buffer"
            | b"--follow-symlinks"
            | b"--batch-all-objects"
            | b"--unordered"
            | b"-z"
            | b"-Z"
                if !valued => {}
            _ => return false,
        }
    }
    batch
}

/// Whether a `/proc/<pid>/environ` image hands git configuration.
#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
fn injects_config(environ: &[u8]) -> bool {
    environ
        .split(|b| *b == 0)
        .any(|e| e.starts_with(b"GIT_CONFIG"))
}

/// Whether a batch reader's thread count, read before and after its children,
/// was one both times.
#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
fn one_thread(before: Option<u64>, after: Option<u64>) -> bool {
    before == Some(1) && after == Some(1)
}

/// Whether a single-threaded process has never had a child, so no hook, pager
/// or helper has run under it: none is listed, no reaped child's page faults
/// are counted against it, and `SIGCHLD` is not ignored (which reaps without
/// counting). With one thread, the leader's `children` file is the whole
/// list, so `task/` is not walked; a process with more threads answers false.
#[cfg_attr(target_os = "macos", allow(dead_code))] // The Linux /proc scan.
fn never_had_a_child(dir: &std::path::Path, pid: u32) -> std::io::Result<bool> {
    crate::fs::fault("lock_proc_status")?;
    let status = std::fs::read_to_string(dir.join("status"))?;
    let ignored = status
        .lines()
        .find_map(|l| l.strip_prefix("SigIgn:"))
        .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok());
    if ignored.is_none_or(|mask| mask & (1 << (libc::SIGCHLD - 1)) != 0) {
        return Ok(false);
    }
    let stat = || {
        crate::fs::fault("lock_proc_stat")?;
        std::fs::read(dir.join("stat"))
    };
    let threads = |stat: &[u8]| parse_stat(stat).map(|(_, _, threads)| threads);
    let before = threads(&stat()?);
    scan_pause("lock_proc_children_read", pid)?;
    crate::fs::fault("lock_proc_children")?;
    let children = dir.join("task").join(pid.to_string()).join("children");
    if !std::fs::read_to_string(children)?.trim().is_empty() {
        return Ok(false);
    }
    // Read after the list: a child reaped since then is counted here.
    let stat = stat()?;
    let after = threads(&stat);
    let stat = String::from_utf8_lossy(&stat);
    // comm (field 2) can contain spaces and closing parentheses; the fields
    // after it start at 3. cminflt is 11 and cmajflt 13.
    Ok(one_thread(before, after)
        && stat.rsplit_once(") ").is_some_and(|(_, rest)| {
            let fields: Vec<&str> = rest.split_whitespace().collect();
            fields.get(8) == Some(&"0") && fields.get(10) == Some(&"0")
        }))
}

/// The values by which a command line and an environment name a repository:
/// `-C`, `--git-dir`, `--work-tree`, `GIT_DIR`, `GIT_WORK_TREE` and
/// `GIT_COMMON_DIR`.
fn selectors<'a>(args: &[&'a [u8]], env: &[&'a [u8]]) -> Vec<&'a [u8]> {
    let mut found = vec![];
    for (i, arg) in args.iter().enumerate() {
        if matches!(*arg, b"-C" | b"--git-dir" | b"--work-tree") {
            found.extend(args.get(i + 1).copied());
        }
        for key in [&b"--git-dir="[..], b"--work-tree="] {
            found.extend(arg.strip_prefix(key));
        }
    }
    for entry in env {
        for key in [&b"GIT_DIR="[..], b"GIT_WORK_TREE=", b"GIT_COMMON_DIR="] {
            found.extend(entry.strip_prefix(key));
        }
    }
    found
}

/// Whether a command line and an environment name a place that `inside` finds in
/// the repository: an argument whole, an option's value after its first `=` (so
/// a path that itself contains `=` is still read in full), or one of the
/// [`selectors`]. An argument that does not resolve is not a path. A selector
/// that does not resolve is an error when nothing else is inside, unless it
/// names nothing. The selectors come first: what is learnt of one that is moved
/// meanwhile is not learnt again, and a look at it as a plain argument drops it.
fn names(
    args: &[&[u8]],
    env: &[&[u8]],
    inside: impl Fn(&[u8]) -> std::io::Result<bool>,
) -> std::io::Result<bool> {
    let mut unresolved = None;
    for value in selectors(args, env) {
        match inside(value) {
            Ok(true) => return Ok(true),
            Ok(false) => {}
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) => {}
            Err(e) => {
                unresolved.get_or_insert(e);
            }
        }
    }
    let probe = |value: &[u8]| inside(value).unwrap_or(false);
    let probed = args.iter().filter(|a| !a.is_empty()).any(|a| {
        probe(a)
            || (a.starts_with(b"--")
                && a.iter()
                    .position(|b| *b == b'=')
                    .is_some_and(|i| probe(&a[i + 1..])))
    });
    match unresolved {
        Some(error) if !probed => Err(error),
        _ => Ok(probed),
    }
}

/// The macOS form of [`in_use`], through libproc and `KERN_PROCARGS2`. It
/// applies the Linux rule: a process holding the lock open, or a git working
/// in the repository, keeps it, and so does a fact about a process that cannot
/// be read, unless the process has exited or belongs to another user, whom the
/// kernel does not show. No git process counts as a batch reader here.
#[cfg(target_os = "macos")]
mod mac_scan {
    use super::*;
    use crate::platform::Seen;

    pub(super) fn in_use(project: &Project, key: (u64, u64)) -> Option<(LockClearReason, String)> {
        let scan = || -> std::io::Result<Option<(LockClearReason, String)>> {
            crate::fs::fault("lock_proc_self_fd")?;
            let repository = Repository::of(project)?;
            for pid in platform::all_pids()? {
                if let Some(found) = patiently(pid, &repository, key)? {
                    return Ok(Some(found));
                }
            }
            Ok(None)
        };
        scan().unwrap_or_else(|error| {
            Some((
                LockClearReason::ProcessUnknown,
                format!("cannot inspect processes for lock use: {error}"),
            ))
        })
    }

    /// How long a process that cannot be read is looked at again, as the
    /// Linux scan does for one exiting: a git's stub hands over to the real
    /// git, and an exiting process goes, well within it.
    const PATIENCE: Duration = Duration::from_secs(2);

    /// [`look`], again while the process cannot be read. One still unread
    /// after [`PATIENCE`] is an unknown that keeps the lock.
    fn patiently(
        pid: libc::pid_t,
        repository: &Repository,
        key: (u64, u64),
    ) -> std::io::Result<Option<(LockClearReason, String)>> {
        let started = Instant::now();
        loop {
            match look(pid, repository, key) {
                Err(_) if started.elapsed() < PATIENCE => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                seen => return seen,
            }
        }
    }

    fn look(
        pid: libc::pid_t,
        repository: &Repository,
        key: (u64, u64),
    ) -> std::io::Result<Option<(LockClearReason, String)>> {
        let unread = |e: std::io::Error, what: &str| {
            std::io::Error::new(e.kind(), format!("process {pid} {what}: {e}"))
        };
        match platform::open_files(pid).map_err(|e| unread(e, "descriptors"))? {
            Seen::Read(files) if files.contains(&key) => {
                return Ok(Some((
                    LockClearReason::LockInUse,
                    format!("held open by process {pid}"),
                )));
            }
            // Hidden descriptors leave the question whether it is a git working
            // here, as the Linux scan does for a descriptor list it may not read.
            Seen::Read(_) | Seen::Denied => {}
            Seen::Gone => return Ok(None),
        }
        let exe = match platform::executable(pid).map_err(|e| unread(e, "executable"))? {
            Seen::Read(exe) => Some(exe),
            Seen::Denied => None,
            Seen::Gone => return Ok(None),
        };
        let (args, env) = match platform::arguments(pid).map_err(|e| unread(e, "arguments"))? {
            Seen::Read(found) => found,
            Seen::Gone => return Ok(None),
            Seen::Denied => match &exe {
                Some(exe) if !runs_git(exe) => return Ok(None),
                // A git whose arguments cannot be read keeps the lock.
                _ => {
                    return Err(std::io::Error::other(format!(
                        "process {pid}: the arguments of a git cannot be read"
                    )));
                }
            },
        };
        let git =
            exe.as_deref().is_some_and(runs_git) || args.first().is_some_and(|a| names_git(a));
        if !git {
            return Ok(None);
        }
        let cwd = match platform::working_directory(pid).map_err(|e| unread(e, "cwd"))? {
            Seen::Read(cwd) => cwd,
            Seen::Gone => return Ok(None),
            Seen::Denied => {
                return Err(std::io::Error::other(format!(
                    "process {pid}: the working directory of a git cannot be read"
                )));
            }
        };
        // macOS withholds the environment of a protected process, such as the
        // `/usr/bin/git` stub before it hands over to the real git.
        if env.is_empty() {
            return Err(std::io::Error::other(format!(
                "process {pid}: the environment of a git cannot be read"
            )));
        }
        let args: Vec<&[u8]> = args.iter().map(Vec::as_slice).collect();
        let env: Vec<&[u8]> = env.iter().map(Vec::as_slice).collect();
        if works_in(&cwd, &args, &env, repository).map_err(|e| unread(e, "path"))? {
            return Ok(Some((
                LockClearReason::LiveGitProcess,
                format!("git process {pid} is running in this repository"),
            )));
        }
        Ok(None)
    }

    /// Whether `path` is in the repository, by each of its ancestors.
    fn under(path: &std::path::Path, repository: &Repository) -> std::io::Result<bool> {
        let path = std::fs::canonicalize(path)?;
        for dir in path.ancestors() {
            if repository.is(&std::fs::metadata(dir)?) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether a git with these facts works in the repository.
    fn works_in(
        cwd: &std::path::Path,
        args: &[&[u8]],
        env: &[&[u8]],
        repository: &Repository,
    ) -> std::io::Result<bool> {
        // A live process is somewhere. A working directory that no longer
        // resolves, as one removed under it, cannot be placed: the path the
        // kernel gives can be stale after a rename, or cut short. So it keeps
        // the lock, whatever repository it was in, until that git ends.
        if under(cwd, repository)? {
            return Ok(true);
        }
        names(args, env, |value| {
            under(&cwd.join(OsStr::from_bytes(value)), repository)
        })
    }
}

/// Hold the place `path` leads to, which needs no permission on the place itself.
#[cfg(target_os = "linux")]
fn hold(path: &std::path::Path) -> std::io::Result<File> {
    hold_with(path, 0)
}

#[cfg(target_os = "linux")]
fn hold_with(path: &std::path::Path, flags: i32) -> std::io::Result<File> {
    // Not `OpenOptions`: it drops the bits of `O_ACCMODE` from custom flags, and
    // musl's has `O_PATH` in it, which would leave a plain open for reading.
    let path = CString::new(path.as_os_str().as_bytes())?;
    loop {
        match crate::fs::open_at(libc::AT_FDCWD, &path, libc::O_PATH | flags, 0) {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            opened => return opened.map(File::from),
        }
    }
}

/// A path that leads through a held directory, whatever its name is now.
#[cfg(target_os = "linux")]
fn through(held: &File, name: &std::path::Path) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("/proc/self/fd/{}", held.as_raw_fd())).join(name)
}

/// An absolute path, or one below its root, as a process sees it: in its mount
/// namespace and from its root.
#[cfg(target_os = "linux")]
fn seen_from(pid: u32, path: &std::path::Path) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("/proc/{pid}/root"))
        .join(path.strip_prefix("/").unwrap_or(path))
}

#[cfg(target_os = "linux")]
fn same_dir(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

/// The mount a held place was reached through.
#[cfg(target_os = "linux")]
fn mount_id(held: &File) -> std::io::Result<String> {
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", held.as_raw_fd()))?;
    info.lines()
        .find_map(|line| line.strip_prefix("mnt_id:"))
        .map(|id| id.trim().to_string())
        .ok_or_else(|| std::io::Error::other("no mount is shown for it"))
}

/// The directory that holds `place`, by the path the kernel shows for it, which
/// starts at Rivet's root, or at the top of another mount namespace, and not at
/// the process's own root. An error unless `place` is found in the directory
/// that path leads to, which takes every directory above it being searchable.
#[cfg(target_os = "linux")]
fn above(place: &File, pid: u32) -> std::io::Result<File> {
    let shown = platform::dir_path(place.as_raw_fd())?;
    let root = platform::dir_path(hold(&seen_from(pid, "/".as_ref()))?.as_raw_fd())?;
    let within = shown.strip_prefix(root).map_err(std::io::Error::other)?;
    let parent = within
        .parent()
        .ok_or_else(|| std::io::Error::other("it is the root of its process"))?;
    scan_pause("lock_proc_above_read", pid)?;
    let up = hold(&seen_from(pid, parent))?;
    scan_pause("lock_proc_above_held", pid)?;
    if leads_back(&up, place, &shown)? {
        Ok(up)
    } else {
        Err(std::io::Error::other("its path leads elsewhere"))
    }
}

/// Whether the held directory `up` has `at` under the last name of its `path`,
/// itself and no symlink to it, in the same mount. The kernel marks a deleted directory by a suffix that a
/// name can also have, so both readings are tried.
#[cfg(target_os = "linux")]
fn leads_back(up: &File, at: &File, path: &std::path::Path) -> std::io::Result<bool> {
    let name = path.file_name().unwrap_or_default().as_bytes();
    let (here, mount) = (at.metadata()?, mount_id(at)?);
    let found = |name: &[u8]| -> std::io::Result<bool> {
        let child = through(up, OsStr::from_bytes(name).as_ref());
        let child = hold_with(&child, libc::O_NOFOLLOW)?;
        Ok(same_dir(&child.metadata()?, &here) && mount_id(&child)? == mount)
    };
    Ok(found(name).unwrap_or(false)
        || name
            .strip_suffix(b" (deleted)")
            .is_some_and(|name| found(name).unwrap_or(false)))
}

/// Whether a held place is in the repository. That it is not counts only when
/// the place shows the same path after the walk as before: a rename meanwhile
/// can lead the walk up a way the place no longer hangs from. Every error is
/// about a place that exists, so none reads as a name for nothing.
#[cfg(target_os = "linux")]
fn stands_in(place: &File, pid: u32, repository: &Repository) -> std::io::Result<bool> {
    let unknown = |error: std::io::Error| std::io::Error::other(error.to_string());
    let shown = || platform::dir_path(place.as_raw_fd()).map_err(unknown);
    let before = shown()?;
    if climbs_to(place, pid, repository).map_err(unknown)? {
        return Ok(true);
    }
    if shown()? != before {
        return Err(std::io::Error::other(
            "it was renamed or deleted during the scan",
        ));
    }
    Ok(false)
}

/// Whether the walk up from a held place meets the repository, by the ancestors
/// it has in the mount namespace it was opened in. The walk ends where the kernel shows `/`,
/// or where `..` stays, as at the deleted root of a detached mount. The same
/// directory in another mount is no end: one mounted on its own child is that.
/// Ancestors that cannot be followed are an error.
#[cfg(target_os = "linux")]
fn climbs_to(place: &File, pid: u32, repository: &Repository) -> std::io::Result<bool> {
    let mut at = if place.metadata()?.is_dir() {
        place.try_clone()?
    } else {
        above(place, pid)?
    };
    loop {
        let here = at.metadata()?;
        if repository.is(&here) {
            return Ok(true);
        }
        let path = platform::dir_path(at.as_raw_fd())?;
        if path == std::path::Path::new("/") {
            return Ok(false);
        }
        let up = match hold(&through(&at, "..".as_ref())) {
            // `at` may not be searched, so `..` does not lead out of it.
            Err(error) if error.raw_os_error() == Some(libc::EACCES) => {
                above(&at, pid).map_err(|_| error)?
            }
            up => up?,
        };
        if mount_id(&up)? == mount_id(&at)? {
            if same_dir(&up.metadata()?, &here) {
                return Ok(false);
            }
        } else if !leads_back(&up, &at, &path)? {
            // A mount made since covers what was above `at`: `..` led into it.
            return Err(std::io::Error::other(
                "a mount covers a directory above it, or one may not be searched",
            ));
        }
        at = up;
        scan_pause("lock_proc_climbed", pid)?;
    }
}

/// Whether the git at `/proc/<pid>` works in the repository: its working
/// directory is in it, or its arguments or environment [name](names) a place
/// that is. Each is looked up in the process's mount namespace, from its root or
/// its working directory. Two things on the way are not followed as the process
/// would: an absolute symlink starts at Rivet's root, and `..` leads out of a
/// root that is not the top of its namespace. A fact that cannot be read is an
/// error unless the process has exited.
#[cfg(target_os = "linux")]
fn targets(dir: &std::path::Path, pid: u32, repository: &Repository) -> std::io::Result<bool> {
    let cwd = match scan_fault("lock_proc_cwd", pid).and_then(|()| hold(&dir.join("cwd"))) {
        Ok(cwd) => cwd,
        Err(error) if departed(&error) => return Ok(false),
        Err(error) => return Err(unread(error, pid, "cwd")),
    };
    if stands_in(&cwd, pid, repository).map_err(|error| unread(error, pid, "cwd"))? {
        return Ok(true);
    }
    let inside = |value: &[u8]| -> std::io::Result<bool> {
        scan_fault("lock_proc_resolve", pid)?;
        let value = std::path::Path::new(OsStr::from_bytes(value));
        let place = if value.is_absolute() {
            hold(&seen_from(pid, value))
        } else {
            hold(&through(&cwd, value))
        };
        stands_in(&place?, pid, repository)
    };
    // `None` once the process has exited.
    let read = |file: &str, point: &str| match scan_fault(point, pid)
        .and_then(|()| std::fs::read(dir.join(file)))
    {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if departed(&error) => Ok(None),
        Err(error) => Err(unread(error, pid, file)),
    };
    let Some(args) = read("cmdline", "lock_proc_cmdline")? else {
        return Ok(false);
    };
    let args: Vec<&[u8]> = args.split(|b| *b == 0).collect();
    // An unresolved name here is reported only if the environment shows nothing.
    let by_args = names(&args, &[], inside);
    if matches!(by_args, Ok(true)) {
        return by_args;
    }
    scan_pause("lock_proc_environ_read", pid)?;
    let Some(env) = read("environ", "lock_proc_environ")? else {
        return Ok(false);
    };
    let env: Vec<&[u8]> = env.split(|b| *b == 0).collect();
    match names(&[], &env, inside) {
        Ok(false) => by_args,
        by_env => by_env,
    }
    .map_err(|error| unread(error, pid, "path"))
}

/// The shown path of the recorded branch's lock, when the branch name is a
/// plain one.
fn branch_lock(branch: &str) -> Option<String> {
    let short = branch.strip_prefix("refs/heads/").unwrap_or(branch);
    let plain = !short.is_empty()
        && !short
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == ".." || p.contains('\0'));
    plain.then(|| format!(".git/refs/heads/{short}.lock"))
}

/// Every `.lock` file in `.git/` (no descent) and anywhere under
/// `.git/refs/`, reached from the held root one `O_NOFOLLOW` directory at a
/// time. A symlink under `.git/refs/` refuses the whole listing.
pub fn list_locks(project: &Project, branch: Option<&str>) -> Result<Vec<LockFile>, StaleLock> {
    let branch_lock = branch.and_then(branch_lock);
    let git = open_dir_at(project.root_fd(), &CString::new(".git").expect("static"))
        .map_err(|e| stale(".git", format!("cannot open .git as a directory: {e}")))?;
    let mut dirs: Vec<OwnedFd> = vec![git];
    let mut found = vec![];
    // Depth-first over `.git` itself (no descent) and the whole `refs` tree.
    let mut stack: Vec<(usize, String, bool)> = vec![(0, ".git".into(), false)];
    while let Some((dir, shown_dir, descend)) = stack.pop() {
        let entries = platform::read_dir(dirs[dir].as_raw_fd())
            .map_err(|e| stale(&shown_dir, format!("cannot list: {e}")))?;
        for entry in entries {
            let entry = entry.map_err(|e| stale(&shown_dir, format!("cannot list: {e}")))?;
            let name = entry.file_name();
            let bytes = name.as_bytes();
            let shown = format!("{shown_dir}/{}", name.to_string_lossy());
            let cname = CString::new(bytes).expect("directory entries hold no NUL");
            let kind = entry
                .file_type()
                .map_err(|e| stale(&shown, e.to_string()))?;
            if kind.is_dir() && (descend || (dir == 0 && bytes == b"refs")) {
                let fd = open_dir_at(dirs[dir].as_raw_fd(), &cname)
                    .map_err(|e| stale(&shown, format!("not a plain directory: {e}")))?;
                dirs.push(fd);
                stack.push((dirs.len() - 1, shown, true));
                continue;
            }
            if (dir == 0 && bytes == b"refs") || (descend && kind.is_symlink()) {
                return Err(stale(shown, "symlinks under .git/refs are not followed"));
            }
            if !bytes.ends_with(b".lock") {
                continue;
            }
            let st = match stat_at(dirs[dir].as_raw_fd(), &cname) {
                Ok(st) => st,
                // Its git finished between the listing and the stat.
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => continue,
                Err(e) => return Err(stale(&shown, e.to_string())),
            };
            let mut pid = None;
            let kind = if dir == 0 {
                match bytes {
                    b"index.lock" => LockKind::Index,
                    b"HEAD.lock" => LockKind::Head,
                    _ => {
                        pid = bytes
                            .strip_prefix(b"next-index-")
                            .and_then(|r| r.strip_suffix(b".lock"))
                            .and_then(|d| std::str::from_utf8(d).ok())
                            .and_then(|d| d.parse::<u32>().ok());
                        if pid.is_some() {
                            LockKind::NextIndex
                        } else {
                            LockKind::Other
                        }
                    }
                }
            } else if branch_lock.as_deref() == Some(shown.as_str()) {
                LockKind::Branch
            } else {
                LockKind::Other
            };
            let modified = mtime(&st);
            let fence = matches!(kind, LockKind::Index)
                .then(|| Fence::at(dirs[dir].as_raw_fd(), &cname).ok())
                .flatten()
                .filter(|f| f.dev == platform::device(&st) && f.ino == st.st_ino);
            found.push(LockFile {
                fence,
                file: shown,
                kind,
                identity: format!(
                    "{}:{}:{}",
                    platform::device(&st),
                    st.st_ino,
                    st.st_mtime as i128 * 1_000_000_000 + st.st_mtime_nsec as i128
                ),
                mtime: modified
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as u64),
                size: st.st_size as u64,
                regular: st.st_mode & libc::S_IFMT == libc::S_IFREG,
                pid,
                modified,
            });
        }
    }
    found.sort_by(|a, b| a.file.cmp(&b.file));
    Ok(found)
}

/// Remove one listed lock, provided the file at its name is still the one
/// listed: the directory is reopened from the held root without following
/// symlinks and the identity re-read through it just before `unlinkat`.
fn remove_lock(project: &Project, lock: &LockFile) -> Result<(), StaleLock> {
    remove_lock_checked(project, lock, false)
}

fn remove_lock_checked(
    project: &Project,
    lock: &LockFile,
    check_size: bool,
) -> Result<(), StaleLock> {
    let parts: Vec<&str> = lock.file.split('/').collect();
    let (name, dirs) = parts.split_last().expect("a lock path");
    let mut dir = open_dir_at(project.root_fd(), &CString::new(".git").expect("static"))
        .map_err(|e| StaleLock::of(lock, format!("cannot open .git: {e}")))?;
    for part in &dirs[1..] {
        let part = CString::new(*part).expect("listed names hold no NUL");
        dir = open_dir_at(dir.as_raw_fd(), &part)
            .map_err(|e| StaleLock::of(lock, format!("not a plain directory: {e}")))?;
    }
    let cname = CString::new(*name).expect("listed names hold no NUL");
    if check_size {
        crate::fs::hook("clear_unowned_lock").map_err(|e| StaleLock::of(lock, e.message))?;
    }
    let st = stat_at(dir.as_raw_fd(), &cname)
        .map_err(|e| StaleLock::of(lock, format!("cannot stat: {e}")))?;
    let identity = format!(
        "{}:{}:{}",
        platform::device(&st),
        st.st_ino,
        st.st_mtime as i128 * 1_000_000_000 + st.st_mtime_nsec as i128
    );
    if identity != lock.identity
        || st.st_mode & libc::S_IFMT != libc::S_IFREG
        || (check_size && st.st_size as u64 != lock.size)
    {
        return Err(StaleLock::of(
            lock,
            "the file was replaced since it was read",
        ));
    }
    // SAFETY: held directory descriptor and NUL-terminated name.
    if unsafe { libc::unlinkat(dir.as_raw_fd(), cname.as_ptr(), 0) } != 0 {
        return Err(StaleLock::of(
            lock,
            format!("cannot remove: {}", std::io::Error::last_os_error()),
        ));
    }
    let _ = platform::sync_dir(dir.as_raw_fd());
    Ok(())
}

/// What the veto finds for one lock, if anything: a process holding it
/// open, a git process working in this repository, or a failed inspection.
pub fn lock_veto(project: &Project, lock: &LockFile) -> Option<String> {
    veto(project, lock).map(|(_, why)| why)
}

fn veto(project: &Project, lock: &LockFile) -> Option<(LockClearReason, String)> {
    let key = lock
        .identity
        .split(':')
        .take(2)
        .map(|n| n.parse::<u64>().unwrap_or(u64::MAX))
        .collect::<Vec<_>>();
    in_use(project, (key[0], key[1]))
}

/// The automatic half of the lock rule: remove `next-index-<pid>.lock`
/// whose name carries the recorded child's PID, once that child is dead.
/// Returns what was removed, and each such file the veto kept, as
/// `stale_git_lock`. Call it holding the Rivet lock.
pub fn clear_next_index(
    project: &Project,
    branch: Option<&str>,
    child: &GitChild,
) -> (Vec<String>, Vec<StaleLock>) {
    let Some(pid) = child.pid else {
        return (vec![], vec![]);
    };
    if !child.dead() {
        return (vec![], vec![]);
    }
    let locks = match list_locks(project, branch) {
        Ok(locks) => locks,
        Err(e) => return (vec![], vec![e]),
    };
    let mut removed = vec![];
    let mut kept = vec![];
    for lock in locks
        .iter()
        .filter(|l| l.kind == LockKind::NextIndex && l.pid == Some(pid))
    {
        if !lock.regular {
            kept.push(StaleLock::of(lock, "not a regular file"));
            continue;
        }
        if let Some(why) = lock_veto(project, lock) {
            kept.push(StaleLock {
                veto: Some(why.clone()),
                ..StaleLock::of(lock, why)
            });
            continue;
        }
        match remove_lock(project, lock) {
            Ok(()) => removed.push(lock.file.clone()),
            Err(e) => kept.push(e),
        }
    }
    (removed, kept)
}

/// The requested half of the lock rule: remove `file`, one of `index.lock`,
/// `HEAD.lock` or the recorded branch's lock, for the record whose child is
/// `child`. Refused unless the child ran and is dead, the file is regular,
/// no older than the child's spawn, still has the reported `identity`, and
/// the veto finds nothing. Call it holding the Rivet lock.
pub fn clear_lock(
    project: &Project,
    branch: Option<&str>,
    child: &GitChild,
    file: &str,
    identity: &str,
) -> Result<String, StaleLock> {
    let locks = list_locks(project, branch)?;
    let Some(lock) = locks.iter().find(|l| l.file == file) else {
        return Err(stale(file, "no such lock file"));
    };
    if !lock.blocking() {
        return Err(StaleLock::of(
            lock,
            "only index.lock, HEAD.lock and the recorded branch's lock are cleared on request",
        ));
    }
    let Some(pid) = child.pid else {
        return Err(StaleLock::of(lock, "no git child ran for this record"));
    };
    if !child.dead() {
        return Err(StaleLock::of(
            lock,
            format!("git child {pid} may still be running"),
        ));
    }
    if !lock.regular {
        return Err(StaleLock::of(lock, "not a regular file"));
    }
    if lock.modified < child.spawned {
        return Err(StaleLock::of(lock, "older than the recorded git child"));
    }
    if lock.identity != identity {
        return Err(StaleLock::of(
            lock,
            "the lock is not the file that was reported; read the new report",
        ));
    }
    if let Some(why) = lock_veto(project, lock) {
        return Err(StaleLock {
            veto: Some(why.clone()),
            ..StaleLock::of(lock, why)
        });
    }
    remove_lock(project, lock)?;
    Ok(lock.file.clone())
}

/// Explicit removal without an owning pending record. The caller holds the
/// project lock, has checked pending ownership, and received the operator's
/// explicit assertion that this repository and its worktrees are quiescent.
pub fn clear_unowned_lock(
    project: &Project,
    branch: Option<&str>,
    file: &str,
    identity: &str,
    size: u64,
    may_own: impl Fn(&LockFile) -> bool,
) -> Result<String, Diagnostic> {
    let refused = |reason, detail: String| {
        Diagnostic::new(ErrorCode::ClearLockRefused, detail).with_lock_reason(reason)
    };
    let locks =
        list_locks(project, branch).map_err(|e| refused(LockClearReason::LockUnknown, e.detail))?;
    let lock = locks
        .iter()
        .find(|l| l.file == file)
        .ok_or_else(|| refused(LockClearReason::LockMissing, "no such reported lock".into()))?;
    if may_own(lock) {
        return Err(refused(
            LockClearReason::PendingRecords,
            "a pending record may own this lock or has a live git child; use its op".into(),
        ));
    }
    if !lock.blocking() || !lock.regular {
        return Err(refused(
            LockClearReason::UnsupportedLock,
            "expected a regular index.lock, HEAD.lock or current branch lock".into(),
        ));
    }
    if lock.identity != identity || lock.size != size {
        return Err(refused(
            LockClearReason::IdentityMismatch,
            "the lock differs from the report; read status again".into(),
        ));
    }
    if SystemTime::now()
        .duration_since(lock.modified)
        .map_or(true, |age| age < Duration::from_secs(30))
    {
        return Err(refused(
            LockClearReason::LockRecent,
            "unowned locks must be at least 30 seconds old".into(),
        ));
    }
    crate::fs::fault("unowned_lock_processes")
        .map_err(|e| refused(LockClearReason::ProcessUnknown, e.to_string()))?;
    if !crate::fs::initial_pid_namespace() {
        return Err(refused(
            LockClearReason::ProcessUnknown,
            "requires the host PID namespace for the process veto".into(),
        ));
    }
    if let Some((reason, why)) = veto(project, lock) {
        return Err(refused(reason, why));
    }
    remove_lock_checked(project, lock, true)
        .map_err(|e| refused(LockClearReason::IdentityOrRemoveFailed, e.detail))?;
    Ok(lock.file.clone())
}

/// A blocking lock present after a short bounded retry, for preflight's
/// `git_locked`: a lock its git is about to drop gets a moment to go.
pub fn lingering_lock(project: &Project, branch: Option<&str>) -> Option<String> {
    let mut last = None;
    for attempt in 0..5 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(20));
        }
        last = Some(match list_locks(project, branch) {
            Ok(locks) => locks.iter().find(|l| l.blocking())?.file.clone(),
            Err(e) => format!("{}: {}", e.file, e.detail),
        });
    }
    last
}

#[cfg(test)]
mod veto_tests {
    use super::*;

    fn reads(line: &str) -> bool {
        reads_batches_only(&line.split(' ').map(str::as_bytes).collect::<Vec<_>>())
    }

    #[test]
    fn only_listed_batch_command_lines_are_readers() {
        for line in [
            "git cat-file --batch",
            "git cat-file --batch-check",
            "git cat-file --batch-command",
            "/usr/lib/git-core/git cat-file --batch=%(objectname)",
            "git cat-file --batch-check=%(objecttype) --buffer",
            "git cat-file --batch-command=%(objectsize) -z",
            "git cat-file --follow-symlinks --batch -Z",
            "git cat-file --batch-all-objects --unordered --batch-check",
            "git --no-pager --no-optional-locks cat-file --batch",
            "git --no-replace-objects --literal-pathspecs cat-file --batch",
            "git -C /work cat-file --batch",
            "git --git-dir=/work/.git --work-tree=/work cat-file --batch",
            "git --git-dir /work/.git --work-tree /work cat-file --batch",
        ] {
            assert!(reads(line), "{line}");
        }
        for line in [
            "git",
            "git cat-file",
            "git cat-file --buffer",
            "git cat-file blob HEAD",
            "git cat-file --batch HEAD",
            "git cat-file --batch --textconv",
            "git cat-file --batch --filters",
            "git cat-file --batch --path=a",
            "git cat-file --batch --use-mailmap",
            "git cat-file --batch-ch",
            "git cat-file --buffer=1 --batch",
            "git -c core.fsmonitor=false cat-file --batch",
            "git --config-env=a.b=C cat-file --batch",
            "git -p cat-file --batch",
            "git --paginate cat-file --batch",
            "git --exec-path=/x cat-file --batch",
            "git --namespace=n cat-file --batch",
            "git --bare cat-file --batch",
            "git reader",
            "git update-ref --stdin",
            "git -C cat-file --batch",
            "git-commit cat-file --batch",
            "git-cat-file --batch",
            "sh cat-file --batch",
        ] {
            assert!(!reads(line), "{line}");
        }
        // An empty argument is an argument.
        assert!(!reads("git cat-file --batch "));
    }

    #[test]
    fn a_removed_or_replaced_git_program_is_still_git() {
        let git = |path: &str| runs_git(std::path::Path::new(path));
        for name in ["git", "git-remote-http"] {
            assert!(git(&format!("/usr/lib/git-core/{name}")), "{name}");
            assert!(git(&format!("/usr/lib/git-core/{name} (deleted)")));
        }
        for other in ["sh", "sh (deleted)", "gitk", "git (deleted) (old)"] {
            assert!(!git(&format!("/usr/bin/{other}")), "{other}");
        }
    }

    #[test]
    fn any_config_variable_is_injected_config() {
        for name in [
            "GIT_CONFIG",
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_SYSTEM",
            "GIT_CONFIG_NOSYSTEM",
        ] {
            let environ = format!("HOME=/h\0{name}=x\0PATH=/bin\0");
            assert!(injects_config(environ.as_bytes()), "{name}");
        }
        assert!(!injects_config(
            b"HOME=/h\0GIT_DIR=.git\0GIT_PAGER=cat\0NOT_GIT_CONFIG=1\0"
        ));
    }

    /// A `stat` line with these state, flags and thread count fields.
    fn stat(state: &str, flags: &str, threads: &str) -> Vec<u8> {
        format!("7 (a) b) c) {state} 1 7 7 0 -1 {flags} 9 0 0 0 1 2 0 0 20 0 {threads} 0 33 4096\n")
            .into_bytes()
    }

    #[test]
    fn a_stat_line_is_read_whole_or_not_at_all() {
        assert_eq!(
            parse_stat(&stat("S", "4194560", "3")),
            Some(('S', 4194560, 3))
        );
        for state in ["R", "S", "D", "T", "t", "I", "P", "Z", "X"] {
            assert!(parse_stat(&stat(state, "0", "1")).is_some(), "{state}");
        }
        for line in [
            stat("Q", "0", "1"),
            stat("SS", "0", "1"),
            stat("S", "x", "1"),
            stat("S", "0", "x"),
            stat("S", "0", "-1"),
            b"7 (cat) S 1 7 7 0 -1 0 0".to_vec(),
            b"7 cat S".to_vec(),
            vec![],
        ] {
            let shown = String::from_utf8_lossy(&line).into_owned();
            assert_eq!(parse_stat(&line), None, "{shown}");
        }
    }

    #[test]
    fn a_look_counts_only_by_a_stat_that_shows_the_leader_staying() {
        let judged = |state, flags, threads| after_look(Ok(stat(state, flags, threads))).ok();
        assert_eq!(judged("R", "0", "1"), Some(After::Counts));
        assert_eq!(judged("S", "4194560", "40"), Some(After::Counts));
        // PF_EXITING with the state not yet ended.
        assert_eq!(judged("R", "4", "1"), Some(After::Again { ended: false }));
        assert_eq!(
            judged("D", "4194564", "2"),
            Some(After::Again { ended: false })
        );
        for state in ["Z", "X"] {
            assert_eq!(judged(state, "4", "1"), Some(After::Gone), "{state}");
            for threads in ["0", "2", "40"] {
                assert_eq!(
                    judged(state, "4", threads),
                    Some(After::Again { ended: true }),
                    "{state} {threads}"
                );
            }
        }
        for (state, flags, threads) in [
            ("R", "0", "x"),
            ("Z", "4", "x"),
            ("Q", "0", "1"),
            ("R", "x", "1"),
        ] {
            let error = after_look(Ok(stat(state, flags, threads))).unwrap_err();
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::InvalidData,
                "{state} {flags}"
            );
        }
        let failed = |errno| after_look(Err(std::io::Error::from_raw_os_error(errno)));
        for gone in [libc::ENOENT, libc::ESRCH] {
            assert_eq!(failed(gone).unwrap(), After::Gone);
        }
        for unreadable in [libc::EPERM, libc::EACCES, libc::EINVAL] {
            assert_eq!(
                failed(unreadable).unwrap_err().raw_os_error(),
                Some(unreadable)
            );
        }
    }

    // Reads `/proc/<pid>/stat`, which the Linux scan alone uses.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_running_a_zombie_and_a_reaped_process_are_told_apart() {
        let read = |pid: u32| after_look(std::fs::read(format!("/proc/{pid}/stat"))).unwrap();
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let pid = child.id();
        assert_eq!(read(pid), After::Counts);
        child.kill().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        // Killed and not reaped: a zombie once it has finished exiting.
        while read(pid) != After::Gone {
            assert!(Instant::now() < deadline, "{:?}", read(pid));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(std::path::Path::new(&format!("/proc/{pid}/stat")).exists());
        child.wait().unwrap();
        assert_eq!(read(pid), After::Gone);
    }

    #[test]
    fn a_batch_reader_has_one_thread_before_and_after() {
        assert!(one_thread(Some(1), Some(1)));
        for other in [Some(0), Some(2), None] {
            assert!(!one_thread(other, Some(1)), "{other:?}");
            assert!(!one_thread(Some(1), other), "{other:?}");
        }
    }

    #[test]
    fn an_argv0_names_git_by_its_file_name() {
        for name in [
            "git",
            "/usr/bin/git",
            "git-remote-http",
            "/x/git-upload-pack",
        ] {
            assert!(names_git(name.as_bytes()), "{name}");
        }
        for name in [
            "",
            "gitk",
            "sh",
            "/git/sh",
            "git.old",
            "mygit",
            "/usr/lib/systemd/systemd",
        ] {
            assert!(!names_git(name.as_bytes()), "{name}");
        }
    }

    #[test]
    fn every_way_of_naming_a_repository_is_a_selector() {
        let split = |text: &'static str| text.split(' ').map(str::as_bytes).collect::<Vec<_>>();
        let args = split(
            "git -C a --git-dir b --work-tree c --git-dir=d --work-tree=e -c k=v --namespace=n log f",
        );
        let env =
            split("GIT_DIR=g GIT_WORK_TREE=h GIT_COMMON_DIR=i GIT_PAGER=j HOME=k MY_GIT_DIR=l");
        let expected = split("a b c d e");
        assert_eq!(selectors(&args, &[]), expected);
        assert_eq!(selectors(&[], &env), split("g h i"));
        // An option with no value names nothing.
        assert!(selectors(&split("git -C"), &[]).is_empty());
    }

    #[test]
    fn only_the_mounted_procfs_counts_as_noaccess() {
        let line = |device: &str, at: &str, kind: &str, options: &str| {
            format!("31 25 {device} / {at} rw,relatime shared:5 - {kind} proc {options}\n")
        };
        for options in ["rw,hidepid=noaccess", "rw,hidepid=1,gid=7"] {
            let table = line("0:9", "/", "ext4", "rw") + &line("0:5", "/proc", "proc", options);
            assert!(noaccess_mount(&table, "0:5"), "{options}");
        }
        for table in [
            line("0:5", "/proc", "proc", "rw"),
            line("0:5", "/proc", "proc", "rw,hidepid=invisible"),
            line("0:5", "/proc", "proc", "rw,hidepid=ptraceable"),
            line("0:6", "/proc", "proc", "rw,hidepid=noaccess"),
            line("0:5", "/srv/proc", "proc", "rw,hidepid=noaccess"),
            line("0:5", "/proc", "tmpfs", "rw,hidepid=noaccess"),
            "31 25 0:5 / /proc rw,hidepid=noaccess\n".to_string(),
            String::new(),
        ] {
            assert!(!noaccess_mount(&table, "0:5"), "{table}");
        }
    }
}
