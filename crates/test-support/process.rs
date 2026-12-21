//! What a fixture needs to know about another process. Linux reads `/proc`;
//! macOS asks `ps`, libproc and sysctl. Test-only, and independent of the
//! engine's own platform layer, so the tests do not grade it with itself.
#![allow(dead_code)] // This module is compiled separately into each test binary.

use std::path::PathBuf;

/// The first letter of the process's state as `ps -o stat=` shows it (`Z`
/// for a zombie awaiting its parent), or `None` when no process has `pid`.
pub fn state(pid: u32) -> Option<char> {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat.rsplit_once(") ")?.1.chars().next()
    }
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/bin/ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .output()
            .expect("ps for a process state");
        String::from_utf8_lossy(&out.stdout).trim().chars().next()
    }
}

/// Running: the process exists and is not a zombie awaiting its parent.
pub fn running(pid: u32) -> bool {
    state(pid).is_some_and(|s| s != 'Z')
}

/// Every path `pid` holds open as a file descriptor.
pub fn open_paths(pid: u32) -> std::io::Result<Vec<PathBuf>> {
    #[cfg(target_os = "linux")]
    {
        let mut paths = vec![];
        for fd in std::fs::read_dir(format!("/proc/{pid}/fd"))? {
            if let Ok(path) = std::fs::read_link(fd?.path()) {
                paths.push(path);
            }
        }
        Ok(paths)
    }
    #[cfg(target_os = "macos")]
    {
        macos::open_paths(pid as libc::c_int)
    }
}

/// Whether descriptor `fd` of `pid` is a pipe.
pub fn holds_pipe(pid: u32, fd: i32) -> std::io::Result<bool> {
    #[cfg(target_os = "linux")]
    {
        let target = std::fs::read_link(format!("/proc/{pid}/fd/{fd}"))?;
        Ok(target.to_string_lossy().starts_with("pipe:"))
    }
    #[cfg(target_os = "macos")]
    {
        /// `PROX_FDTYPE_PIPE` from `<sys/proc_info.h>`.
        const PROX_FDTYPE_PIPE: u32 = 6;
        let listed = macos::descriptors(pid as libc::c_int)?
            .into_iter()
            .find(|d| d.proc_fd == fd)
            .ok_or_else(|| std::io::Error::from_raw_os_error(libc::EBADF))?;
        Ok(listed.proc_fdtype == PROX_FDTYPE_PIPE)
    }
}

/// The environment `pid` was started with, one `KEY=value` entry each.
pub fn environ(pid: u32) -> std::io::Result<Vec<Vec<u8>>> {
    #[cfg(target_os = "linux")]
    {
        let environ = std::fs::read(format!("/proc/{pid}/environ"))?;
        Ok(environ
            .split(|b| *b == 0)
            .filter(|entry| !entry.is_empty())
            .map(<[u8]>::to_vec)
            .collect())
    }
    #[cfg(target_os = "macos")]
    {
        macos::arguments(pid as libc::c_int).map(|(_, env)| env)
    }
}

/// The boot time, in seconds since the epoch.
pub fn boot_time() -> u64 {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/stat")
            .unwrap()
            .lines()
            .find_map(|l| l.strip_prefix("btime "))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: a zeroed timeval is a valid out-parameter.
        let mut boot: libc::timeval = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::timeval>();
        // SAFETY: a NUL-terminated name and an out-parameter of the stated length.
        let ret = unsafe {
            libc::sysctlbyname(
                c"kern.boottime".as_ptr(),
                (&raw mut boot).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(ret, 0, "{}", std::io::Error::last_os_error());
        boot.tv_sec as u64
    }
}

/// A pid no process can have.
pub fn unused_pid() -> u64 {
    #[cfg(target_os = "linux")]
    {
        // `pid_max` is one more than the largest pid the kernel allocates (proc(5)).
        std::fs::read_to_string("/proc/sys/kernel/pid_max")
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }
    #[cfg(target_os = "macos")]
    {
        // XNU allocates pids below its fixed `PID_MAX` (99999) and wraps
        // before reaching it; there is no sysctl to read.
        99_999
    }
}

#[cfg(target_os = "macos")]
pub mod macos {
    use std::ffi::{OsStr, c_int, c_void};
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;

    /// `struct proc_fileinfo` from `<sys/proc_info.h>`; libc does not carry it.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ProcFileInfo {
        fi_openflags: u32,
        fi_status: u32,
        fi_offset: libc::off_t,
        fi_type: i32,
        fi_guardflags: u32,
    }

    /// `struct vnode_fdinfowithpath`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VnodeFdInfoWithPath {
        pfi: ProcFileInfo,
        pvip: libc::vnode_info_path,
    }

    const PROC_PIDFDVNODEPATHINFO: c_int = 2;

    fn error() -> std::io::Error {
        std::io::Error::last_os_error()
    }

    fn path(raw: &libc::vnode_info_path) -> Option<PathBuf> {
        // SAFETY: `vip_path` is MAXPATHLEN bytes of C characters.
        let bytes: &[u8] = unsafe {
            std::slice::from_raw_parts(
                raw.vip_path.as_ptr().cast(),
                std::mem::size_of_val(&raw.vip_path),
            )
        };
        let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
        (end > 0).then(|| PathBuf::from(OsStr::from_bytes(&bytes[..end])))
    }

    /// `proc_bsdinfo`, or the errno that refused it.
    pub fn bsd_info(pid: c_int) -> std::io::Result<libc::proc_bsdinfo> {
        // SAFETY: a zeroed plain C struct is a valid out-parameter.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as c_int;
        // SAFETY: an out-parameter of the stated size.
        let got = unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size)
        };
        if got != size {
            return Err(error());
        }
        Ok(info)
    }

    /// Every pid on the system.
    pub fn all_pids() -> std::io::Result<Vec<c_int>> {
        loop {
            // SAFETY: a null buffer asks for the count.
            let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
            if count <= 0 {
                return Err(error());
            }
            let mut pids = vec![0 as c_int; count as usize + 64];
            let bytes = (pids.len() * std::mem::size_of::<c_int>()) as c_int;
            // SAFETY: a buffer of the stated size.
            let got = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
            if got < 0 {
                return Err(error());
            }
            if (got as usize) < pids.len() {
                pids.truncate(got as usize);
                return Ok(pids);
            }
        }
    }

    /// The executable's path.
    pub fn executable(pid: c_int) -> std::io::Result<PathBuf> {
        let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: a buffer of the stated size.
        let got = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        if got <= 0 {
            return Err(error());
        }
        buf.truncate(got as usize);
        Ok(PathBuf::from(OsStr::from_bytes(&buf)))
    }

    /// The working directory.
    pub fn cwd(pid: c_int) -> std::io::Result<Option<PathBuf>> {
        // SAFETY: a zeroed plain C struct is a valid out-parameter.
        let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as c_int;
        // SAFETY: an out-parameter of the stated size.
        let got = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                (&raw mut info).cast(),
                size,
            )
        };
        if got != size {
            return Err(error());
        }
        Ok(path(&info.pvi_cdir))
    }

    /// Every descriptor the process holds, with its `PROX_FDTYPE_*` kind.
    pub fn descriptors(pid: c_int) -> std::io::Result<Vec<libc::proc_fdinfo>> {
        let entry = std::mem::size_of::<libc::proc_fdinfo>();
        loop {
            // SAFETY: a null buffer asks for the size.
            let need = unsafe {
                libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0)
            };
            if need <= 0 {
                return Err(error());
            }
            let capacity = need as usize / entry + 16;
            let mut fds: Vec<libc::proc_fdinfo> = Vec::with_capacity(capacity);
            // SAFETY: a buffer of the stated size.
            let got = unsafe {
                libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDLISTFDS,
                    0,
                    fds.as_mut_ptr().cast::<c_void>(),
                    (capacity * entry) as c_int,
                )
            };
            if got <= 0 {
                return Err(error());
            }
            let count = got as usize / entry;
            assert!(
                count <= capacity,
                "the kernel reported more than the buffer holds"
            );
            // SAFETY: the kernel filled `count` entries, which fit.
            unsafe { fds.set_len(count) };
            if count < capacity {
                return Ok(fds);
            }
        }
    }

    /// Every path the process holds open as a vnode descriptor. A descriptor
    /// closed while it is listed is skipped.
    pub fn open_paths(pid: c_int) -> std::io::Result<Vec<PathBuf>> {
        let mut paths = vec![];
        for fd in descriptors(pid)? {
            if fd.proc_fdtype != libc::PROX_FDTYPE_VNODE as u32 {
                continue;
            }
            // SAFETY: a zeroed plain C struct is a valid out-parameter.
            let mut info: VnodeFdInfoWithPath = unsafe { std::mem::zeroed() };
            let size = std::mem::size_of::<VnodeFdInfoWithPath>() as c_int;
            // SAFETY: an out-parameter of the stated size.
            let got = unsafe {
                libc::proc_pidfdinfo(
                    pid,
                    fd.proc_fd,
                    PROC_PIDFDVNODEPATHINFO,
                    (&raw mut info).cast(),
                    size,
                )
            };
            if got != size {
                let e = error();
                if e.raw_os_error() == Some(libc::EBADF) {
                    continue;
                }
                return Err(e);
            }
            paths.extend(path(&info.pvip));
        }
        Ok(paths)
    }

    /// The arguments and the environment the process was started with
    /// (`KERN_PROCARGS2`).
    #[allow(clippy::type_complexity)]
    pub fn arguments(pid: c_int) -> std::io::Result<(Vec<Vec<u8>>, Vec<Vec<u8>>)> {
        let mut argmax: c_int = 0;
        let mut len = std::mem::size_of::<c_int>();
        let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
        // SAFETY: an out-parameter of the stated size.
        if unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                2,
                (&raw mut argmax).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        } != 0
        {
            return Err(error());
        }
        let mut buf = vec![0u8; argmax as usize];
        let mut len = buf.len();
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        // SAFETY: a buffer of the stated size.
        if unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        } != 0
        {
            return Err(error());
        }
        buf.truncate(len);
        let malformed = || std::io::Error::other("malformed KERN_PROCARGS2");
        let argc = i32::from_ne_bytes(buf.get(..4).ok_or_else(malformed)?.try_into().unwrap());
        let mut rest = &buf[4..];
        // The executable path, then NUL padding, then argv and envp.
        let end = rest.iter().position(|b| *b == 0).ok_or_else(malformed)?;
        rest = &rest[end..];
        let start = rest.iter().position(|b| *b != 0).unwrap_or(rest.len());
        rest = &rest[start..];
        let mut strings = rest.split(|b| *b == 0);
        let args: Vec<Vec<u8>> = strings
            .by_ref()
            .take(argc.max(0) as usize)
            .map(<[u8]>::to_vec)
            .collect();
        let env = strings
            .take_while(|s| !s.is_empty())
            .map(<[u8]>::to_vec)
            .collect();
        Ok((args, env))
    }
}
