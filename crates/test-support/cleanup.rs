//! Test-thread lifetime ownership; no production write or recovery semantics.
use std::cell::RefCell;
use std::path::{Path, PathBuf};

thread_local! {
    static FIXTURES: RefCell<Vec<Owner>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn register(owner: Owner) {
    FIXTURES.with(|fixtures| fixtures.borrow_mut().push(owner));
}

pub(super) struct Owner {
    path: PathBuf,
    keep: bool,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    identity: (u64, u64),
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    born: Result<u64, String>,
}

impl Owner {
    pub(super) fn reserve(parent: &Path, name: &str) -> Self {
        // Take the cutoff before allocation: even a process in the same clock
        // tick must be inspected. Older processes cannot be fixture children.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let born = process_clock();
        let path = super::scratch_in(parent, name);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            let metadata = std::fs::symlink_metadata(&path).unwrap();
            (metadata.dev(), metadata.ino())
        };
        Self {
            path,
            keep: std::env::var_os("MARKRIVET_KEEP_FIXTURES").is_some_and(|v| v == "1"),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            identity,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            born,
        }
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    fn remove(&self) -> Result<(), String> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use std::os::unix::fs::MetadataExt;
            let Some(metadata) = missing_ok(std::fs::symlink_metadata(&self.path))? else {
                return Ok(());
            };
            if !metadata.is_dir() || (metadata.dev(), metadata.ino()) != self.identity {
                return Err("container identity changed".into());
            }
            let born = *self.born.as_ref().map_err(Clone::clone)?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            // Exiting children can briefly make /proc links unreadable. Recheck
            // instead of turning that exit race into a retained passing fixture.
            loop {
                match quiescent(&self.path, born) {
                    Ok(()) => break,
                    Err(why) if std::time::Instant::now() >= deadline => return Err(why),
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
                }
            }
            std::fs::remove_dir_all(&self.path).map_err(|e| e.to_string())
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        Err("process inspection requires Linux or macOS".into())
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        let reason = if self.keep {
            Some("MARKRIVET_KEEP_FIXTURES=1".to_string())
        } else {
            self.remove().err()
        };
        if let Some(reason) = reason {
            // Destructors also run while unwinding: preserve the original panic.
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "kept fixture {}: {reason}",
                self.path.display()
            );
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn missing_ok<T>(result: std::io::Result<T>) -> Result<Option<T>, String> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(target_os = "linux")]
fn process_clock() -> Result<u64, String> {
    let uptime = std::fs::read_to_string("/proc/uptime").map_err(|e| e.to_string())?;
    let seconds: f64 = uptime
        .split_whitespace()
        .next()
        .ok_or("missing uptime")?
        .parse()
        .map_err(|e: std::num::ParseFloatError| e.to_string())?;
    // SAFETY: sysconf has no pointer arguments.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if ticks <= 0 || !seconds.is_finite() || seconds < 0.0 {
        return Err("cannot determine process clock".into());
    }
    // /proc/uptime is rounded to hundredths. Keep a full second of margin.
    Ok(((seconds * ticks as f64) as u64).saturating_sub(ticks as u64))
}

#[cfg(target_os = "linux")]
fn quiescent(root: &Path, born: u64) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    let entries = std::fs::read_dir("/proc").map_err(|e| e.to_string())?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let Ok(pid) = name.to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == std::process::id() {
            continue;
        }
        let process = entry.path();
        // Fixtures launch ordinary children under the test runner's identity.
        // System daemons cannot be those children; their proc files are often private.
        use std::os::unix::fs::MetadataExt;
        let Some(metadata) = missing_ok(std::fs::metadata(&process))? else {
            continue;
        };
        // SAFETY: getuid has no arguments or failure mode.
        if metadata.uid() != unsafe { libc::getuid() } {
            continue;
        }
        let Some(stat) = missing_ok(std::fs::read_to_string(process.join("stat")))? else {
            continue;
        };
        let fields: Vec<_> = stat
            .rsplit_once(") ")
            .ok_or("malformed process stat")?
            .1
            .split_whitespace()
            .collect();
        let start: u64 = fields
            .get(19)
            .ok_or("missing process start")?
            .parse()
            .map_err(|e: std::num::ParseIntError| e.to_string())?;
        if start < born {
            continue;
        }
        let inspect = || -> Result<(), String> {
            if let Some(args) = missing_ok(std::fs::read(process.join("cmdline")))?
                && args
                    .split(|b| *b == 0)
                    .any(|arg| Path::new(std::ffi::OsStr::from_bytes(arg)).starts_with(root))
            {
                return Err("command names fixture".into());
            }
            // A leader can exit while its worker still holds a descriptor.
            let Some(tasks) = missing_ok(std::fs::read_dir(process.join("task")))? else {
                return Ok(());
            };
            for task in tasks {
                let task = task.map_err(|e| e.to_string())?.path();
                for link in [task.join("cwd"), task.join("exe")] {
                    if missing_ok(std::fs::read_link(link))?.is_some_and(|p| p.starts_with(root)) {
                        return Err("working directory or executable uses fixture".into());
                    }
                }
                let Some(fds) = missing_ok(std::fs::read_dir(task.join("fd")))? else {
                    continue;
                };
                for fd in fds {
                    let fd = fd.map_err(|e| e.to_string())?;
                    if missing_ok(std::fs::read_link(fd.path()))?
                        .is_some_and(|p| p.starts_with(root))
                    {
                        return Err("open descriptor uses fixture".into());
                    }
                }
            }
            Ok(())
        };
        inspect().map_err(|why| format!("process {pid}: {why}"))?;
    }
    Ok(())
}

/// Wall-clock microseconds, the unit of a macOS process's start time. Keep a
/// full second of margin, as on Linux.
#[cfg(target_os = "macos")]
fn process_clock() -> Result<u64, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?;
    Ok((now.as_micros() as u64).saturating_sub(1_000_000))
}

/// The macOS counterpart of the `/proc` walk above: every process of this
/// user started since `born`, checked for a fixture path in its arguments,
/// working directory, executable or open descriptors. macOS has no
/// per-thread working directory or descriptor table to walk.
#[cfg(target_os = "macos")]
fn quiescent(root: &Path, born: u64) -> Result<(), String> {
    use super::process::macos;
    use std::os::unix::ffi::OsStrExt;
    // A process that exits while it is inspected holds nothing; anything
    // else that refuses inspection keeps the fixture.
    let gone = |pid: libc::c_int| super::process::state(pid as u32).is_none_or(|s| s == 'Z');
    // SAFETY: getuid has no arguments or failure mode.
    let uid = unsafe { libc::getuid() };
    for pid in macos::all_pids().map_err(|e| e.to_string())? {
        if pid as u32 == std::process::id() || pid == 0 {
            continue;
        }
        let Ok(info) = macos::bsd_info(pid) else {
            // System processes refuse; ours exited or became zombies.
            continue;
        };
        if info.pbi_uid != uid || info.pbi_status == libc::SZOMB {
            continue;
        }
        let start = info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec;
        if start < born {
            continue;
        }
        let inspect = || -> Result<(), String> {
            let (args, _) = macos::arguments(pid).map_err(|e| e.to_string())?;
            if args
                .iter()
                .any(|arg| Path::new(std::ffi::OsStr::from_bytes(arg)).starts_with(root))
            {
                return Err("command names fixture".into());
            }
            let cwd = macos::cwd(pid).map_err(|e| e.to_string())?;
            let exe = macos::executable(pid).map_err(|e| e.to_string())?;
            if cwd.is_some_and(|p| p.starts_with(root)) || exe.starts_with(root) {
                return Err("working directory or executable uses fixture".into());
            }
            if macos::open_paths(pid)
                .map_err(|e| e.to_string())?
                .iter()
                .any(|p| p.starts_with(root))
            {
                return Err("open descriptor uses fixture".into());
            }
            Ok(())
        };
        match inspect() {
            Ok(()) => {}
            Err(_) if gone(pid) => {}
            Err(why) => return Err(format!("process {pid}: {why}")),
        }
    }
    Ok(())
}
