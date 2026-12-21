//! What differs between Linux and macOS, behind one signature each.
//!
//! Code that can be the same on both is the same, so the Linux tests cover it.
//! A fact macOS cannot supply here is reported as unknown, never guessed.

use std::ffi::{CStr, CString, OsStr, OsString};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// The errno of reading an extended attribute a file does not have.
#[cfg(target_os = "linux")]
pub(crate) const NO_ATTRIBUTE: i32 = libc::ENODATA;
#[cfg(target_os = "macos")]
pub(crate) const NO_ATTRIBUTE: i32 = libc::ENOATTR;

/// Whether another process's descriptors, directory and arguments can be read
/// to say who holds a lock. Where they cannot, every lock counts as held.
pub(crate) const INSPECTS_PROCESSES: bool = cfg!(any(target_os = "linux", target_os = "macos"));

fn check(ret: libc::c_int) -> std::io::Result<()> {
    if ret < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// `st_dev` as `MetadataExt::dev` gives it: macOS's is a signed 32-bit number.
#[allow(clippy::unnecessary_cast)]
pub(crate) fn device(st: &libc::stat) -> u64 {
    st.st_dev as u64
}

/// Make a directory's entries durable.
///
/// On macOS `fsync` hands them to the drive, which may hold them in its cache;
/// only `F_FULLFSYNC` asks the drive to write them out. A volume without it
/// fails the sync rather than claiming durability.
pub(crate) fn sync_dir(dir: RawFd) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    // SAFETY: fsync takes any descriptor and rejects an invalid one.
    let ret = unsafe { libc::fsync(dir) };
    #[cfg(target_os = "macos")]
    // SAFETY: F_FULLFSYNC takes no argument and rejects an invalid descriptor.
    let ret = unsafe { libc::fcntl(dir, libc::F_FULLFSYNC) };
    check(ret)
}

/// The path a held directory has now.
pub(crate) fn dir_path(dir: RawFd) -> std::io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    return std::fs::read_link(format!("/proc/self/fd/{dir}"));
    #[cfg(target_os = "macos")]
    {
        let mut buf = vec![0u8; libc::PATH_MAX as usize];
        // SAFETY: F_GETPATH writes a NUL-terminated path of at most PATH_MAX bytes.
        check(unsafe { libc::fcntl(dir, libc::F_GETPATH, buf.as_mut_ptr()) })?;
        let path = CStr::from_bytes_until_nul(&buf).map_err(std::io::Error::other)?;
        Ok(PathBuf::from(OsStr::from_bytes(path.to_bytes())))
    }
}

/// A path by which a child process can open `name` in a held directory.
///
/// Linux's goes through this process's descriptor, so it follows the directory
/// through a rename. macOS has no path that does: its `/.vol` form is turned
/// into a name before the lookup. That one is the directory's name now, so the
/// caller checks [`names_dir`] on both sides of the child's run.
pub(crate) fn path_in(dir: RawFd, name: &str) -> std::io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    return Ok(format!("/proc/{}/fd/{dir}/{name}", std::process::id()).into());
    #[cfg(target_os = "macos")]
    return Ok(dir_path(dir)?.join(name));
}

/// Whether `path` names an entry of this held directory, and not of another
/// that has taken its name.
pub(crate) fn names_dir(path: &Path, dir: RawFd) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: a zeroed stat is a valid out-parameter.
    let mut held: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: an owned out-parameter; fstat rejects an invalid descriptor.
    check(unsafe { libc::fstat(dir, &mut held) })?;
    let Some(parent) = path.parent() else {
        return Ok(false);
    };
    match std::fs::metadata(parent) {
        Ok(named) => Ok((named.dev(), named.ino()) == (device(&held), held.st_ino)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// The running executable, for a child that must run the same one.
pub(crate) fn self_exe() -> std::io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    return Ok("/proc/self/exe".into());
    #[cfg(target_os = "macos")]
    return std::env::current_exe();
}

/// A pipe closed on exec. macOS sets the flag after creating it, so a child
/// another thread starts in between inherits the ends.
pub(crate) fn pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    #[cfg(target_os = "linux")]
    // SAFETY: a two-element array is the out-parameter pipe2 expects.
    check(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) })?;
    #[cfg(target_os = "macos")]
    // SAFETY: a two-element array is the out-parameter pipe expects.
    check(unsafe { libc::pipe(fds.as_mut_ptr()) })?;
    // SAFETY: two fresh descriptors, owned from here on.
    let ends = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    #[cfg(target_os = "macos")]
    for end in [&ends.0, &ends.1] {
        // SAFETY: an owned descriptor; only its close-on-exec flag changes.
        check(unsafe { libc::fcntl(end.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) })?;
    }
    Ok(ends)
}

/// In a forked child, ask to be killed when the parent dies. macOS has no such
/// request: a git already told to run finishes, and recovery waits for it.
///
/// # Safety
/// Async-signal-safe, for use between fork and exec.
pub(crate) unsafe fn die_with_parent() -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    // SAFETY: PR_SET_PDEATHSIG takes a signal number and touches no memory.
    check(unsafe {
        libc::prctl(
            libc::PR_SET_PDEATHSIG,
            libc::SIGKILL as libc::c_ulong,
            0,
            0,
            0,
        )
    })?;
    Ok(())
}

/// A descriptor that polls readable once `pid` exits, where the kernel has one.
pub(crate) fn exit_descriptor(pid: libc::pid_t) -> Option<OwnedFd> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: pidfd_open takes a pid and flags and returns a descriptor.
        let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as RawFd;
        // SAFETY: a fresh descriptor from pidfd_open.
        (raw >= 0).then(|| unsafe { OwnedFd::from_raw_fd(raw) })
    }
    #[cfg(target_os = "macos")]
    {
        let _ = pid;
        None
    }
}

/// An id this boot of the machine has and no other does.
pub(crate) fn boot_id() -> Option<String> {
    #[cfg(target_os = "linux")]
    let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    #[cfg(target_os = "macos")]
    let id = {
        let mut buf = [0u8; 64];
        let mut len = buf.len();
        // SAFETY: a NUL-terminated name and a writable buffer of the given length.
        check(unsafe {
            libc::sysctlbyname(
                c"kern.bootsessionuuid".as_ptr(),
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        })
        .ok()?;
        CStr::from_bytes_until_nul(&buf)
            .ok()?
            .to_str()
            .ok()?
            .to_owned()
    };
    let id = id.trim();
    (!id.is_empty()).then(|| id.to_owned())
}

/// What tells a process from a later one with its pid, and whether it has
/// exited unreaped. `start` counts clock ticks since boot on Linux and
/// microseconds since the epoch on macOS.
pub(crate) struct ProcessState {
    pub(crate) start: u64,
    pub(crate) zombie: bool,
}

pub(crate) fn process_state(pid: u32) -> Option<ProcessState> {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // comm (field 2) can contain spaces and closing parentheses.
        let (_, fields) = stat.rsplit_once(") ")?;
        Some(ProcessState {
            start: fields.split_whitespace().nth(19)?.parse().ok()?,
            zombie: fields.starts_with('Z'),
        })
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: integers and byte arrays, for which all-zero is valid.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // The argument 1 asks for a process that has exited unreaped too.
        // SAFETY: a writable buffer of the given length.
        let read = unsafe {
            libc::proc_pidinfo(
                libc::pid_t::try_from(pid).ok()?,
                libc::PROC_PIDTBSDINFO,
                1,
                (&raw mut info).cast(),
                size,
            )
        };
        (read == size && info.pbi_pid == pid).then(|| ProcessState {
            start: info
                .pbi_start_tvsec
                .saturating_mul(1_000_000)
                .saturating_add(info.pbi_start_tvusec),
            zombie: info.pbi_status == libc::SZOMB,
        })
    }
}

/// The names of a held file's extended attributes, NUL-terminated, into `buf`.
pub(crate) fn list_attributes(file: RawFd, buf: &mut [u8]) -> std::io::Result<usize> {
    let names = buf.as_mut_ptr().cast();
    #[cfg(target_os = "linux")]
    // SAFETY: a writable buffer of the given length.
    let len = unsafe { libc::flistxattr(file, names, buf.len()) };
    #[cfg(target_os = "macos")]
    // SAFETY: as above, with no options.
    let len = unsafe { libc::flistxattr(file, names, buf.len(), 0) };
    usize::try_from(len).map_err(|_| std::io::Error::last_os_error())
}

pub(crate) fn get_attribute(file: RawFd, name: &CStr, buf: &mut [u8]) -> std::io::Result<usize> {
    let value = buf.as_mut_ptr().cast();
    #[cfg(target_os = "linux")]
    // SAFETY: a NUL-terminated name and a writable buffer of the given length.
    let len = unsafe { libc::fgetxattr(file, name.as_ptr(), value, buf.len()) };
    #[cfg(target_os = "macos")]
    // SAFETY: as above, from position 0 with no options.
    let len = unsafe { libc::fgetxattr(file, name.as_ptr(), value, buf.len(), 0, 0) };
    usize::try_from(len).map_err(|_| std::io::Error::last_os_error())
}

pub(crate) fn set_attribute(file: RawFd, name: &CStr, value: &[u8]) -> std::io::Result<()> {
    let bytes = value.as_ptr().cast();
    #[cfg(target_os = "linux")]
    // SAFETY: a NUL-terminated name and a readable buffer of the given length.
    let ret = unsafe { libc::fsetxattr(file, name.as_ptr(), bytes, value.len(), 0) };
    #[cfg(target_os = "macos")]
    // SAFETY: as above, at position 0 with no options.
    let ret = unsafe { libc::fsetxattr(file, name.as_ptr(), bytes, value.len(), 0, 0) };
    check(ret)
}

/// What a held file carries that would make a replacement unsafe: on macOS,
/// a flag that forbids changing or removing it (`chflags uchg`, `uappnd`).
pub(crate) fn unlisted_metadata(file: RawFd) -> std::io::Result<Option<&'static str>> {
    #[cfg(target_os = "linux")]
    {
        let _ = file;
        Ok(None)
    }
    #[cfg(target_os = "macos")]
    {
        let locked = libc::UF_IMMUTABLE | libc::UF_APPEND | libc::SF_IMMUTABLE | libc::SF_APPEND;
        Ok((file_flags(file)? & locked != 0)
            .then_some("immutable or append-only files are not written"))
    }
}

/// Whether a file on the volume holding this descriptor keeps its inode number
/// when it is written to. macOS makes one up for an empty file on exFAT or FAT
/// and gives another once it has content, so a lock file created empty there
/// is not recognised again.
pub(crate) fn stable_inodes(file: RawFd) -> std::io::Result<bool> {
    #[cfg(target_os = "linux")]
    {
        let _ = file;
        Ok(true)
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: a zeroed statfs is a valid out-parameter.
        let mut volume: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: a held descriptor and an owned out-parameter.
        check(unsafe { libc::fstatfs(file, &mut volume) })?;
        // SAFETY: the kernel NUL-terminates the type name within its array.
        let kind = unsafe { CStr::from_ptr(volume.f_fstypename.as_ptr()) };
        Ok(!matches!(kind.to_bytes(), b"exfat" | b"msdos"))
    }
}

/// What one read of another process found.
#[cfg(target_os = "macos")]
#[derive(Debug)]
pub(crate) enum Seen<T> {
    Read(T),
    /// The process has exited, or its pid is not in use.
    Gone,
    /// The kernel refuses to show it to this user.
    Denied,
}

/// What a failed libproc call means, from `errno`. A refusal says only that
/// this part of the process is hidden: the caller decides what that leaves.
#[cfg(target_os = "macos")]
fn proc_error<T>(_pid: libc::pid_t) -> std::io::Result<Seen<T>> {
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ESRCH) => Ok(Seen::Gone),
        Some(libc::EPERM | libc::EACCES) => Ok(Seen::Denied),
        _ => Err(error),
    }
}

/// Every pid on the machine.
#[cfg(target_os = "macos")]
pub(crate) fn all_pids() -> std::io::Result<Vec<libc::pid_t>> {
    let mut room = 1024usize;
    loop {
        let mut pids = vec![0 as libc::pid_t; room];
        let bytes = (room * std::mem::size_of::<libc::pid_t>()) as libc::c_int;
        // SAFETY: a writable buffer of the given length.
        let n = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        // There is always at least this process, so none at all is a failure.
        if n <= 0 {
            return Err(std::io::Error::other(format!(
                "the process list cannot be read: {}",
                std::io::Error::last_os_error()
            )));
        }
        let n = n as usize;
        // A full buffer may have cut the list short.
        if n < room {
            pids.truncate(n);
            pids.retain(|p| *p > 0);
            return Ok(pids);
        }
        room *= 2;
    }
}

// sys/proc_info.h: what PROC_PIDFDVNODEPATHINFO fills in.
#[cfg(target_os = "macos")]
const PROC_PIDFDVNODEPATHINFO: libc::c_int = 2;
#[cfg(target_os = "macos")]
#[repr(C)]
struct ProcFileInfo {
    fi_openflags: u32,
    fi_status: u32,
    fi_offset: libc::off_t,
    fi_type: i32,
    fi_guardflags: u32,
}
#[cfg(target_os = "macos")]
#[repr(C)]
struct VnodeFdInfoWithPath {
    pfi: ProcFileInfo,
    pvip: libc::vnode_info_path,
}

/// The device and inode of every file a process holds open.
///
/// The kernel sizes its answer from the descriptor table as it was before it
/// walked it, so a table that grows meanwhile can be cut short. The size is
/// read again afterwards, and a list read while it grew is read again.
#[cfg(target_os = "macos")]
pub(crate) fn open_files(pid: libc::pid_t) -> std::io::Result<Seen<Vec<(u64, u64)>>> {
    let entry = std::mem::size_of::<libc::proc_fdinfo>();
    let need = || {
        // SAFETY: a null buffer asks for the size the list needs.
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) }
    };
    let mut fds: Vec<libc::proc_fdinfo> = vec![];
    for attempt in 0.. {
        let before = need();
        if before <= 0 {
            return proc_error(pid);
        }
        let room = before as usize / entry + 64;
        // SAFETY: plain integers, for which all-zero is valid.
        fds = vec![unsafe { std::mem::zeroed() }; room];
        // SAFETY: a writable buffer of the given length.
        let got = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDLISTFDS,
                0,
                fds.as_mut_ptr().cast(),
                (room * entry) as libc::c_int,
            )
        };
        if got <= 0 {
            return proc_error(pid);
        }
        let after = need();
        if after <= 0 {
            return proc_error(pid);
        }
        let got = got as usize / entry;
        if got < room && after <= before {
            fds.truncate(got);
            break;
        }
        if attempt == 4 {
            return Err(std::io::Error::other(format!(
                "process {pid} kept opening descriptors while it was read"
            )));
        }
    }
    let mut files = vec![];
    for fd in &fds {
        if fd.proc_fdtype != libc::PROX_FDTYPE_VNODE as u32 {
            continue;
        }
        // SAFETY: integers and byte arrays, for which all-zero is valid.
        let mut info: VnodeFdInfoWithPath = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<VnodeFdInfoWithPath>() as libc::c_int;
        // SAFETY: a writable buffer of the given length.
        let read = unsafe {
            libc::proc_pidfdinfo(
                pid,
                fd.proc_fd,
                PROC_PIDFDVNODEPATHINFO,
                (&raw mut info).cast(),
                size,
            )
        };
        if read == size {
            let stat = &info.pvip.vip_vi.vi_stat;
            files.push((u64::from(stat.vst_dev), stat.vst_ino));
            continue;
        }
        // Closed since the list was read, or one the kernel will not show
        // (a protected path): the others are still read.
        match proc_error::<()>(pid) {
            _ if std::io::Error::last_os_error().raw_os_error() == Some(libc::EBADF) => {}
            Ok(Seen::Denied) => {}
            Ok(Seen::Gone) => return Ok(Seen::Gone),
            Ok(Seen::Read(())) => unreachable!("proc_error never reads"),
            Err(e) => return Err(e),
        }
    }
    Ok(Seen::Read(files))
}

/// The path of a process's program, or its name alone once the file is deleted
/// or replaced, as an application updating itself does: it has no path then.
#[cfg(target_os = "macos")]
pub(crate) fn executable(pid: libc::pid_t) -> std::io::Result<Seen<PathBuf>> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: a writable buffer of the given length.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        if std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT) {
            return started_name(pid);
        }
        return proc_error(pid);
    }
    buf.truncate(n as usize);
    Ok(Seen::Read(PathBuf::from(OsStr::from_bytes(&buf))))
}

/// The file name a process was started under, cut to the kernel's 16 bytes. The
/// kernel keeps it from the start and gives it for every user's processes.
#[cfg(target_os = "macos")]
fn started_name(pid: libc::pid_t) -> std::io::Result<Seen<PathBuf>> {
    // SAFETY: integers and a byte array, for which all-zero is valid.
    let mut info: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdshortinfo>() as libc::c_int;
    // SAFETY: a writable buffer of the given length.
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDT_SHORTBSDINFO,
            0,
            (&raw mut info).cast(),
            size,
        )
    };
    if n != size {
        return proc_error(pid);
    }
    let name: Vec<u8> = info
        .pbsi_comm
        .iter()
        .map(|c| c.to_ne_bytes()[0])
        .take_while(|b| *b != 0)
        .collect();
    if name.is_empty() {
        return Err(std::io::Error::other("its file is gone and it has no name"));
    }
    Ok(Seen::Read(PathBuf::from(OsStr::from_bytes(&name))))
}

/// A process's working directory.
#[cfg(target_os = "macos")]
pub(crate) fn working_directory(pid: libc::pid_t) -> std::io::Result<Seen<PathBuf>> {
    // SAFETY: integers and byte arrays, for which all-zero is valid.
    let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    // SAFETY: a writable buffer of the given length.
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            (&raw mut info).cast(),
            size,
        )
    };
    if n != size {
        return proc_error(pid);
    }
    // SAFETY: the kernel NUL-terminates the path within the array.
    let path = unsafe { CStr::from_ptr(info.pvi_cdir.vip_path.as_ptr().cast()) };
    Ok(Seen::Read(PathBuf::from(OsStr::from_bytes(
        path.to_bytes(),
    ))))
}

/// A process's arguments, then its environment, each one string per entry.
#[cfg(target_os = "macos")]
pub(crate) type ArgumentArea = (Vec<Vec<u8>>, Vec<Vec<u8>>);

/// A process's arguments and environment (`KERN_PROCARGS2`).
#[cfg(target_os = "macos")]
pub(crate) fn arguments(pid: libc::pid_t) -> std::io::Result<Seen<ArgumentArea>> {
    let mut max: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>();
    let mut name = [libc::CTL_KERN, libc::KERN_ARGMAX];
    // SAFETY: a two-level name and an integer out-parameter of the given size.
    check(unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            2,
            (&raw mut max).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    })?;
    let mut buf = vec![0u8; max as usize];
    let mut len = buf.len();
    let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    // SAFETY: a three-level name and a writable buffer of the given length.
    if unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        // An exited or unreaped process answers EINVAL, and one exiting can
        // answer EIO; anything but a process seen gone or unreaped is unknown.
        let error = std::io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::EINVAL | libc::ESRCH) => Ok(Seen::Gone),
            Some(libc::EPERM | libc::EACCES) => proc_error(pid),
            _ => match u32::try_from(pid).ok().map(process_state) {
                Some(None) => Ok(Seen::Gone),
                Some(Some(state)) if state.zombie => Ok(Seen::Gone),
                _ => Err(error),
            },
        };
    }
    buf.truncate(len);
    let bad = || std::io::Error::other(format!("process {pid}: malformed argument area"));
    let (count, rest) = buf.split_at_checked(4).ok_or_else(bad)?;
    let count = i32::from_ne_bytes(count.try_into().expect("four bytes"));
    let count = usize::try_from(count).map_err(|_| bad())?;
    // The executable path, then NUL padding, then argv and the environment.
    let start = rest.iter().position(|b| *b == 0).ok_or_else(bad)?;
    let mut strings = rest[start..]
        .split(|b| *b == 0)
        .skip_while(|s| s.is_empty());
    let args: Vec<Vec<u8>> = strings.by_ref().take(count).map(<[u8]>::to_vec).collect();
    if args.len() != count {
        return Err(bad());
    }
    // Every later string, an empty entry skipped rather than taken as the end.
    // The kernel's own `key=value` strings after the environment come too; none
    // names a repository. The kernel may withhold the environment of a
    // protected process, which leaves it empty: the caller decides.
    let env = strings
        .filter(|s| !s.is_empty())
        .map(<[u8]>::to_vec)
        .collect();
    Ok(Seen::Read((args, env)))
}

/// A held file's flags (`chflags`).
#[cfg(target_os = "macos")]
pub(crate) fn file_flags(file: RawFd) -> std::io::Result<u32> {
    // SAFETY: a zeroed stat is a valid out-parameter.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: an owned out-parameter.
    check(unsafe { libc::fstat(file, &mut st) })?;
    Ok(st.st_flags)
}

#[cfg(target_os = "macos")]
pub(crate) fn set_file_flags(file: RawFd, flags: u32) -> std::io::Result<()> {
    // SAFETY: a held descriptor; fchflags takes the flags by value.
    check(unsafe { libc::fchflags(file, flags) })
}

/// Drop a held file's access control list and flags, so its owner can remove
/// it again: a temporary file can carry a list that denies deleting it.
#[cfg(target_os = "macos")]
pub(crate) fn clear_protection(file: RawFd) -> std::io::Result<()> {
    // SAFETY: returns an allocated empty list, or null with errno set.
    let acl = unsafe { acl_init(0) };
    if acl.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a held descriptor and the list just allocated.
    let set = check(unsafe { acl_set_fd_np(file, acl, ACL_TYPE_EXTENDED) });
    // SAFETY: the list acl_init allocated, freed once.
    unsafe { acl_free(acl) };
    set.and_then(|()| set_file_flags(file, 0))
}

// sys/acl.h, which the libc crate does not bind.
#[cfg(target_os = "macos")]
const ACL_TYPE_EXTENDED: libc::c_int = 0x100;
#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn acl_get_fd_np(fd: libc::c_int, kind: libc::c_int) -> *mut libc::c_void;
    fn acl_set_fd_np(fd: libc::c_int, acl: *mut libc::c_void, kind: libc::c_int) -> libc::c_int;
    fn acl_to_text(acl: *mut libc::c_void, len: *mut libc::ssize_t) -> *mut libc::c_char;
    fn acl_from_text(text: *const libc::c_char) -> *mut libc::c_void;
    fn acl_free(object: *mut libc::c_void) -> libc::c_int;
    fn acl_init(count: libc::c_int) -> *mut libc::c_void;
}

/// A held file's access control list as text, or `None` when it has none.
#[cfg(target_os = "macos")]
pub(crate) fn acl_text(file: RawFd) -> std::io::Result<Option<CString>> {
    // SAFETY: returns an allocated list, or null with errno set.
    let acl = unsafe { acl_get_fd_np(file, ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        return match std::io::Error::last_os_error() {
            // No list, or a volume that has none.
            e if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTSUP)) => Ok(None),
            e => Err(e),
        };
    }
    // SAFETY: a list acl_get_fd_np allocated; a null length pointer is allowed.
    let text = unsafe { acl_to_text(acl, std::ptr::null_mut()) };
    let read = if text.is_null() {
        Err(std::io::Error::last_os_error())
    } else {
        // SAFETY: acl_to_text returns a NUL-terminated string it allocated.
        let owned = unsafe { CStr::from_ptr(text) }.to_owned();
        // SAFETY: freed once, by the function that frees what acl_to_text allocates.
        unsafe { acl_free(text.cast()) };
        Ok(Some(owned))
    };
    // SAFETY: the list acl_get_fd_np allocated, freed once.
    unsafe { acl_free(acl) };
    read
}

/// Give a held file the access control list `text` describes.
#[cfg(target_os = "macos")]
pub(crate) fn set_acl_text(file: RawFd, text: &CStr) -> std::io::Result<()> {
    // SAFETY: a NUL-terminated string; returns an allocated list or null.
    let acl = unsafe { acl_from_text(text.as_ptr()) };
    if acl.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a held descriptor and the list just allocated.
    let set = check(unsafe { acl_set_fd_np(file, acl, ACL_TYPE_EXTENDED) });
    // SAFETY: the list acl_from_text allocated, freed once.
    unsafe { acl_free(acl) };
    set
}

/// Whether a name is spelled as the directory stores it. A case-insensitive
/// or normalization-insensitive directory opens `Tracking.md` for a file it
/// stores as `tracking.md`; a write through that spelling would publish it
/// under the other name.
///
/// On Linux an ASCII name is checked by one lookup with every letter's case
/// swapped: only when that finds the same file can the directory be insensitive
/// (a casefolded one folds case and normalization together), and only then is it
/// listed. macOS normalizes on case-sensitive volumes too, where `K.md` opens a
/// file stored under the Kelvin sign, so there every name, like every other
/// name on Linux, is looked for in a listing.
pub(crate) fn spelled_as_stored(dir: RawFd, name: &CStr) -> std::io::Result<bool> {
    let bytes = name.to_bytes();
    if cfg!(target_os = "linux") && bytes.is_ascii() {
        let swapped: Vec<u8> = bytes
            .iter()
            .map(|b| {
                if b.is_ascii_alphabetic() {
                    b ^ 0x20
                } else {
                    *b
                }
            })
            .collect();
        if swapped == bytes {
            return Ok(true);
        }
        let swapped = CString::new(swapped).expect("no NUL was added");
        let stat = |name: &CStr| -> std::io::Result<libc::stat> {
            // SAFETY: a zeroed stat is a valid out-parameter.
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: a NUL-terminated name and an owned out-parameter.
            check(unsafe {
                libc::fstatat(dir, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW)
            })?;
            Ok(st)
        };
        let named = stat(name)?;
        match stat(&swapped) {
            Ok(other) if (device(&other), other.st_ino) != (device(&named), named.st_ino) => {
                return Ok(true);
            }
            Ok(_) => {}
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) => {
                return Ok(true);
            }
            Err(e) => return Err(e),
        }
    }
    for entry in read_dir(dir)? {
        if entry?.name.as_bytes() == bytes {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Directory,
    Symlink,
    Other,
}

impl Kind {
    pub(crate) fn is_file(self) -> bool {
        self == Kind::File
    }

    pub(crate) fn is_dir(self) -> bool {
        self == Kind::Directory
    }

    pub(crate) fn is_symlink(self) -> bool {
        self == Kind::Symlink
    }
}

/// One name in a directory, and what it was when listed.
#[derive(Debug)]
pub(crate) struct Entry {
    name: OsString,
    kind: Result<Kind, i32>,
}

impl Entry {
    pub(crate) fn file_name(&self) -> OsString {
        self.name.clone()
    }

    pub(crate) fn file_type(&self) -> std::io::Result<Kind> {
        self.kind.map_err(std::io::Error::from_raw_os_error)
    }
}

/// The entries of a held directory, without `.` and `..`.
pub(crate) struct Entries {
    stream: *mut libc::DIR,
    ended: bool,
}

/// List a held directory through its descriptor, so no path is looked up again.
pub(crate) fn read_dir(dir: RawFd) -> std::io::Result<Entries> {
    // A fresh open of the same directory: the stream owns its descriptor and
    // reads from the start, whatever the held one's offset is. Linux reopens the
    // descriptor, which needs only read permission; `.` needs search as well, so
    // macOS refuses a directory that has the first without the second.
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
    #[cfg(target_os = "linux")]
    let raw = {
        let path = CString::new(format!("/proc/self/fd/{dir}")).expect("digits hold no NUL");
        // SAFETY: a NUL-terminated path that lives through the call.
        unsafe { libc::open(path.as_ptr(), flags) }
    };
    #[cfg(target_os = "macos")]
    // SAFETY: a NUL-terminated name; openat rejects an invalid descriptor.
    let raw = unsafe { libc::openat(dir, c".".as_ptr(), flags) };
    check(raw)?;
    // SAFETY: openat returned a fresh descriptor.
    let held = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: a directory descriptor, which the stream takes over on success.
    let stream = unsafe { libc::fdopendir(held.as_raw_fd()) };
    if stream.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let _ = held.into_raw_fd();
    Ok(Entries {
        stream,
        ended: false,
    })
}

/// `readdir` reports an error only through errno, which it leaves alone at the
/// end of the directory.
fn clear_errno() {
    // SAFETY: each returns this thread's errno location.
    unsafe {
        #[cfg(target_os = "linux")]
        let errno = libc::__errno_location();
        #[cfg(target_os = "macos")]
        let errno = libc::__error();
        *errno = 0;
    }
}

impl Iterator for Entries {
    type Item = std::io::Result<Entry>;

    fn next(&mut self) -> Option<Self::Item> {
        while !self.ended {
            clear_errno();
            // SAFETY: an open stream only this iterator reads.
            let entry = unsafe { libc::readdir(self.stream) };
            if entry.is_null() {
                self.ended = true;
                let error = std::io::Error::last_os_error();
                return (error.raw_os_error() != Some(0)).then_some(Err(error));
            }
            // The record is as long as its name, not as its type says, so each
            // field is reached by pointer and the whole is never borrowed.
            // SAFETY: a record readdir returned, valid until the next call.
            let (name, kind) = unsafe {
                (
                    CStr::from_ptr((&raw const (*entry).d_name).cast()).to_owned(),
                    (&raw const (*entry).d_type).read(),
                )
            };
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            let kind = match kind {
                libc::DT_REG => Ok(Kind::File),
                libc::DT_DIR => Ok(Kind::Directory),
                libc::DT_LNK => Ok(Kind::Symlink),
                libc::DT_UNKNOWN => self.stat_kind(&name),
                _ => Ok(Kind::Other),
            };
            return Some(Ok(Entry {
                name: OsStr::from_bytes(name.to_bytes()).to_owned(),
                kind,
            }));
        }
        None
    }
}

impl Entries {
    /// The kind of an entry whose filesystem does not list kinds.
    fn stat_kind(&self, name: &CString) -> Result<Kind, i32> {
        // SAFETY: a zeroed stat is a valid out-parameter.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: the stream's own descriptor, a NUL-terminated name and an
        // owned out-parameter.
        check(unsafe {
            libc::fstatat(
                libc::dirfd(self.stream),
                name.as_ptr(),
                &mut st,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        })
        .map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))?;
        Ok(match st.st_mode & libc::S_IFMT {
            libc::S_IFREG => Kind::File,
            libc::S_IFDIR => Kind::Directory,
            libc::S_IFLNK => Kind::Symlink,
            _ => Kind::Other,
        })
    }
}

impl Drop for Entries {
    fn drop(&mut self) {
        // SAFETY: the stream fdopendir opened, closed once with its descriptor.
        unsafe { libc::closedir(self.stream) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rivet-platform-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(dir).unwrap()
    }

    #[test]
    fn a_held_directory_lists_its_own_entries_after_a_rename() {
        let root = scratch("list");
        let dir = root.join("held");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("plain.md"), "x").unwrap();
        std::fs::create_dir(dir.join("sub")).unwrap();
        std::os::unix::fs::symlink("plain.md", dir.join("link")).unwrap();
        let held = std::fs::File::open(&dir).unwrap();
        std::fs::rename(&dir, root.join("moved")).unwrap();
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("decoy.md"), "x").unwrap();
        let list = || {
            read_dir(held.as_raw_fd())
                .unwrap()
                .map(|e| e.unwrap())
                .map(|e| (e.file_name().into_string().unwrap(), e.file_type().unwrap()))
                .collect::<BTreeMap<_, _>>()
        };
        let want = BTreeMap::from([
            ("link".to_string(), Kind::Symlink),
            ("plain.md".to_string(), Kind::File),
            ("sub".to_string(), Kind::Directory),
        ]);
        assert_eq!(list(), want);
        // A second listing starts over, so the held offset is not shared.
        assert_eq!(list(), want);
        assert_eq!(dir_path(held.as_raw_fd()).unwrap(), root.join("moved"));
        sync_dir(held.as_raw_fd()).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_directory_that_can_be_read_but_not_searched_is_listed() {
        use std::os::unix::fs::PermissionsExt;
        let root = scratch("read-only");
        let dir = root.join("d");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("a.md"), "x").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o444)).unwrap();
        let held = std::fs::File::open(&dir).unwrap();
        let listed = read_dir(held.as_raw_fd()).map(|entries| {
            entries
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect::<Vec<_>>()
        });
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(listed.unwrap(), ["a.md"]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_path_is_told_from_one_in_a_directory_that_took_the_name() {
        let root = scratch("names-dir");
        let dir = root.join("held");
        std::fs::create_dir(&dir).unwrap();
        let held = std::fs::File::open(&dir).unwrap();
        let fd = held.as_raw_fd();
        let named = dir.join("f");
        assert!(names_dir(&path_in(fd, "f").unwrap(), fd).unwrap());
        assert!(names_dir(&named, fd).unwrap());
        std::fs::rename(&dir, root.join("moved")).unwrap();
        assert!(!names_dir(&named, fd).unwrap());
        std::fs::create_dir(&dir).unwrap();
        assert!(!names_dir(&named, fd).unwrap());
        assert!(names_dir(&path_in(fd, "f").unwrap(), fd).unwrap());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn listing_something_else_is_an_error() {
        let root = scratch("not-dir");
        std::fs::write(root.join("f"), "x").unwrap();
        let file = std::fs::File::open(root.join("f")).unwrap();
        let error = read_dir(file.as_raw_fd()).err().unwrap();
        assert_eq!(error.raw_os_error(), Some(libc::ENOTDIR));
        assert!(read_dir(-1).is_err());
        assert!(sync_dir(-1).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_process_is_told_from_one_that_exited() {
        let this = process_state(std::process::id()).unwrap();
        assert!(!this.zombie);
        assert_eq!(process_state(std::process::id()).unwrap().start, this.start);
        assert_eq!(boot_id(), boot_id());
        assert!(boot_id().is_some());
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !process_state(pid).is_some_and(|s| s.zombie) {
            assert!(std::time::Instant::now() < deadline, "never a zombie");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        child.wait().unwrap();
        assert!(process_state(pid).is_none_or(|s| !s.zombie));
    }
}
