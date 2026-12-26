#![allow(dead_code)]
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
#[path = "../../../test-support/mod.rs"]
mod test_support;
use std::time::{Duration, Instant};
#[allow(unused_imports)] // Only the fence assertions use this shared helper.
pub use test_support::birth_time_ns;
#[allow(unused_imports)] // Only the Git fixture binaries use this shared helper.
pub use test_support::git as git_command;
#[cfg(target_os = "linux")]
#[allow(unused_imports)] // Only the binaries that mount something use it.
pub use test_support::namespace;
pub use test_support::scratch;
#[allow(unused_imports)]
// Each binary uses its own share of the process and native-name helpers.
pub use test_support::{NON_UTF8_NAMES, Shut, process, scan, stage_native};

/// Fixture readiness includes multiple Git calls and durable bookkeeping.
/// Keep it above the three production ref-phase budgets plus scheduling slack;
/// individual engine deadlines and deliberate short-budget tests stay unchanged.
pub const FIXTURE_TIMEOUT: Duration = Duration::from_secs(120);
pub const WIDGETS: &str = "tracking/TRACKING_WIDGETS.md";

/// A fresh, exclusively allocated copy of the synthetic tracker example.
pub fn project(name: &str) -> PathBuf {
    let dir = scratch(name);
    copy(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/tracker"),
        &dir,
    );
    dir
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// Clear ambient hooks before a caller adds its explicit per-test overrides.
pub fn without_debug_hooks(command: &mut Command) -> &mut Command {
    for (key, _) in std::env::vars_os() {
        if key
            .to_str()
            .is_some_and(|key| key.starts_with("RIVET_TEST_"))
        {
            command.env_remove(key);
        }
    }
    command
}

/// Every CLI launch starts without ambient debug hooks; tests opt in explicitly.
pub fn raw_command() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_markrivet"));
    without_debug_hooks(&mut c);
    c
}

pub fn command(root: &Path, cmd: &str, env: &[(&str, String)]) -> Command {
    let mut c = raw_command();
    c.arg("--root").arg(root).arg(cmd);
    for (k, v) in env {
        c.env(k, v);
    }
    c.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    c
}

/// Commands whose request takes `lock_timeout_ms`. A test in `request_input.rs`
/// checks this list against the binary.
pub const LOCKING_COMMANDS: [&str; 28] = [
    "adopt",
    "adopt-stay",
    "add-key",
    "append",
    "append-key-item",
    "archive-copy",
    "archive-mkdir",
    "commit-pending",
    "create",
    "delete",
    "delete-key",
    "drop-stay",
    "insert",
    "insert-item",
    "move",
    "prune-snapshot",
    "refresh",
    "rejoin",
    "remove-paragraph-in-section",
    "replace-in-section",
    "revert-item",
    "set",
    "set-key-field",
    "set-key-fields",
    "stamp",
    "stamp-list",
    "update-item",
    "write",
];

/// Let a writer queued behind another wait through a loaded commit: the
/// production default can run out on a busy host and read as an engine refusal.
/// A request that names its own wait keeps it, and an explicit null keeps the
/// production default.
pub fn with_fixture_lock_wait(cmd: &str, request: &Value) -> Value {
    let mut request = request.clone();
    if LOCKING_COMMANDS.contains(&cmd)
        && let Some(fields) = request.as_object_mut()
    {
        fields
            .entry("lock_timeout_ms")
            .or_insert_with(|| json!(FIXTURE_TIMEOUT.as_millis()));
    }
    request
}

/// Start a command on `request`, with the fixture lock wait where it takes one.
/// A test that needs its request sent verbatim uses `command` and `send_request`.
pub fn spawn(root: &Path, cmd: &str, request: &Value, env: &[(&str, String)]) -> Child {
    let request = with_fixture_lock_wait(cmd, request);
    let mut child = command(root, cmd, env).spawn().unwrap();
    send_request(&mut child, request.to_string().as_bytes());
    child
}

/// Write a request to a `markrivet` child and close its stdin. A command that
/// takes no request, or refuses one before reading all of it, can exit first
/// and break the pipe; the caller judges its exit status and response.
pub fn send_request(child: &mut Child, request: &[u8]) {
    if let Err(e) = child.stdin.take().unwrap().write_all(request) {
        assert_eq!(e.kind(), std::io::ErrorKind::BrokenPipe, "{e}");
    }
}

/// Successful recovery fixtures can overlap a process of the host's that is
/// exiting with its main thread gone; the suite's own are kept apart by `scan`.
/// Retry only that conservative /proc refusal, with the original lock identity.
/// Every refused attempt must leave the complete fixture byte-identical.
pub fn recover_when_quiescent(
    root: &Path,
    request: &Value,
    mut attempt: impl FnMut() -> (i32, Value),
) -> (i32, Value) {
    if request.get("clear_lock").is_none() {
        return attempt();
    }
    let before = fixture_bytes(root);
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut observed_exited_leader = false;
    loop {
        let (code, out) = attempt();
        let veto = (code == 2 && out["error"]["code"] == "clear_lock_refused")
            .then(|| quiescence_veto(root, request, &out, observed_exited_leader))
            .flatten();
        let Some(veto) = veto else {
            return (code, out);
        };
        observed_exited_leader = true;
        let after = fixture_bytes(root);
        let changed: Vec<_> = before
            .keys()
            .chain(after.keys())
            .filter(|path| before.get(*path) != after.get(*path))
            .collect();
        assert!(
            changed.is_empty(),
            "refused recovery changed {changed:?}: {out}"
        );
        assert!(
            Instant::now() < deadline,
            "fixture never became quiescent: {out}"
        );
        eprintln!("waiting for fixture process quiescence: {veto}; response {out}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn exited_leader_veto(message: &str) -> bool {
    message.contains("cannot inspect /proc for lock use: process ")
        && message.contains("its main thread has exited while other threads run")
}

/// Pair waiver responses combine identity changes and process vetoes. Recover
/// their evidence in the fixture; an opaque response alone never earns a retry.
fn quiescence_veto(
    root: &Path,
    request: &Value,
    out: &Value,
    observed_exited_leader: bool,
) -> Option<String> {
    let message = out["error"]["message"].as_str()?;
    if exited_leader_veto(message) {
        return Some(message.to_string());
    }
    if message != "fence identity changed or lock has a veto" {
        return None;
    }
    let project = markrivet_core::fs::Project::open(root).unwrap();
    let locks = markrivet_core::git::list_locks(&project, None).unwrap();
    let lock = locks
        .iter()
        .find(|lock| request["clear_lock"] == lock.file)?;
    if request["identity"] != lock.identity {
        eprintln!("opaque waiver refusal: requested {request}; changed lock {lock:?}");
        return None;
    }
    let veto = markrivet_core::git::lock_veto(&project, lock);
    eprintln!(
        "opaque waiver refusal: unchanged identity {}; veto {veto:?}",
        lock.identity
    );
    match veto {
        Some(why) if exited_leader_veto(&why) => Some(why),
        // A proven transient can end between the CLI refusal and this look.
        // The unchanged identity still goes through every engine check again.
        None if observed_exited_leader => {
            Some("previously observed exited-leader veto is gone".into())
        }
        _ => None,
    }
}

pub fn fixture_bytes(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    fn visit(root: &Path, path: &Path, bytes: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>) {
        for entry in std::fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            let value = if kind.is_symlink() {
                let mut value = vec![b'L'];
                value.extend(
                    std::fs::read_link(&path)
                        .unwrap()
                        .as_os_str()
                        .as_encoded_bytes(),
                );
                value
            } else if kind.is_dir() {
                visit(root, &path, bytes);
                vec![b'D']
            } else {
                let mut value = vec![b'F'];
                value.extend(std::fs::read(&path).unwrap());
                value
            };
            bytes.insert(path.strip_prefix(root).unwrap().to_path_buf(), value);
        }
    }
    let mut bytes = std::collections::BTreeMap::new();
    visit(root, root, &mut bytes);
    bytes
}

pub fn finish(child: Child) -> (i32, Value) {
    let out = child.wait_with_output().unwrap();
    let body = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
        json!({"raw": String::from_utf8_lossy(&out.stdout), "stderr": String::from_utf8_lossy(&out.stderr)})
    });
    (out.status.code().unwrap_or(-1), body)
}

pub fn rivet(root: &Path, cmd: &str, request: Value) -> (i32, Value) {
    let home = root.with_extension("git-home");
    std::fs::create_dir_all(&home).unwrap();
    let env = [
        ("HOME", home.display().to_string()),
        ("XDG_CONFIG_HOME", home.display().to_string()),
    ];
    finish(spawn(root, cmd, &request, &env))
}

pub fn read(root: &Path, rel: &str) -> String {
    std::fs::read_to_string(root.join(rel)).unwrap()
}

pub fn stamp(root: &Path, rel: &str) {
    let (_, map) = rivet(root, "map", json!({"path": rel}));
    let (code, out) = rivet(
        root,
        "stamp",
        json!({"path": rel, "guard": map["revision"]}),
    );
    assert_eq!(code, 0, "{out}");
}

/// Open actions across the collection as (title, id, revision).
pub fn open_actions(root: &Path) -> Vec<(String, String, String)> {
    let (code, out) = rivet(
        root,
        "query",
        json!({"collection": "actions", "where": [{"field": "done", "op": "eq", "value": false}]}),
    );
    assert_eq!(code, 0, "{out}");
    out["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["fields"]["title"].as_str().unwrap().to_string(),
                i["id"].as_str().unwrap_or("").to_string(),
                i["revision"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

pub fn item_guard(root: &Path, rel: &str, id: &str) -> String {
    let (_, out) = rivet(
        root,
        "get",
        json!({"path": rel, "select": {"kind": "id", "id": id}}),
    );
    out["revision"].as_str().unwrap().to_string()
}

/// Read the launched child's environment, after ambient hooks were removed and
/// explicit overrides applied. A departed child has no inspectable budget.
pub fn child_git_deadline(child: &Child) -> std::io::Result<Duration> {
    let environ = test_support::process::environ(child.id())?;
    Ok(environ
        .iter()
        .find_map(|entry| entry.strip_prefix(b"RIVET_TEST_GIT_DEADLINE_MS="))
        .and_then(|value| std::str::from_utf8(value).ok())
        .and_then(|value| value.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(markrivet_core::git::DEFAULT_DEADLINE))
}

/// Pause point handshake for `RIVET_TEST_PAUSE=<point>:<dir>`.
pub struct Pause {
    pub dir: PathBuf,
    pub point: &'static str,
}

impl Pause {
    pub fn new(root: &Path, point: &'static str) -> Self {
        let dir = root.with_extension(format!("pause-{point}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Pause { dir, point }
    }

    pub fn env(&self) -> (&'static str, String) {
        (
            "RIVET_TEST_PAUSE",
            format!("{}:{}", self.point, self.dir.display()),
        )
    }

    pub fn wait(&self) {
        assert!(
            self.wait_while(|| true),
            "writer never reached {} within the {FIXTURE_TIMEOUT:?} fixture pause bound",
            self.point
        );
    }

    /// Keep the writer's response when it exits before reaching the hook.
    /// A Git deadline must not turn into an unexplained missing pause marker.
    pub fn wait_for(&self, mut child: Child) -> Child {
        let git_deadline = child_git_deadline(&child)
            .map(|deadline| format!("{deadline:?}"))
            .unwrap_or_else(|error| format!("unavailable ({error})"));
        if !self.wait_while(|| child.try_wait().unwrap().is_none()) {
            let running = child.try_wait().unwrap().is_none();
            if running {
                child.kill().unwrap();
            }
            let (code, out) = finish(child);
            panic!(
                "writer {} before {}: exit {code}, response {out}; \
                 fixture pause bound is {FIXTURE_TIMEOUT:?}, effective Git child deadline is {git_deadline}",
                if running {
                    "was killed at the fixture bound"
                } else {
                    "exited"
                },
                self.point
            );
        }
        child
    }

    fn wait_while(&self, mut running: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + FIXTURE_TIMEOUT;
        while !self.dir.join(format!("{}.reached", self.point)).exists() {
            if !running() || Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    /// Keep a known writer paused beyond the production default lock wait.
    /// `spawn` gives a queued writer a wait longer than this.
    pub fn outlast_lock_timeout(&self) {
        assert!(self.dir.join(format!("{}.reached", self.point)).exists());
        std::thread::sleep(markrivet_core::fs::DEFAULT_LOCK_TIMEOUT + Duration::from_secs(1));
    }

    pub fn release(&self) {
        std::fs::write(self.dir.join(format!("{}.go", self.point)), "").unwrap();
    }
}

/// This host's name, as an Emacs lock written here would carry it.
pub fn host_name() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: a buffer of the stated length, its last byte never written.
    assert_eq!(
        unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len() - 1) },
        0
    );
    let len = buf.iter().position(|b| *b == 0).unwrap();
    String::from_utf8_lossy(&buf[..len]).replace([' ', '\t'], "-")
}

/// This boot's start, in seconds since the epoch.
pub fn boot_time() -> u64 {
    test_support::process::boot_time()
}

/// A pid no process can have.
pub fn unused_pid() -> u64 {
    test_support::process::unused_pid()
}

/// An Emacs lock text naming this test process on this host: live for as
/// long as the test runs.
pub fn live_lock_text() -> String {
    format!("ada@{}.{}:{}", host_name(), std::process::id(), boot_time())
}

/// Emacs's lock for `rel`: `.#<name>` beside it, a symlink holding `text`,
/// or a regular file holding it when `file` is set.
pub fn emacs_lock(root: &Path, rel: &str, text: &str, file: bool) -> PathBuf {
    let target = root.join(rel);
    let name = target.file_name().unwrap().to_string_lossy().into_owned();
    let lock = target.with_file_name(format!(".#{name}"));
    if file {
        std::fs::write(&lock, text).unwrap();
    } else {
        std::os::unix::fs::symlink(text, &lock).unwrap();
    }
    lock
}

/// Whether this test runs in the initial pid namespace, where a pid that
/// names no process proves an Emacs lock dead.
/// macOS has no pid namespaces.
pub fn initial_pid_namespace() -> bool {
    if cfg!(target_os = "macos") {
        return true;
    }
    std::fs::read_link("/proc/self/ns/pid")
        .is_ok_and(|ns| ns.to_string_lossy() == "pid:[4026531836]")
}

/// Set a lock's own mtime (not its target's), in seconds since the epoch.
pub fn set_lock_mtime(lock: &Path, secs: i64) {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(lock.as_os_str().as_bytes()).unwrap();
    let t = libc::timespec {
        tv_sec: secs,
        tv_nsec: 0,
    };
    // SAFETY: a terminated path and two valid timespecs.
    let ret = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            path.as_ptr(),
            [t, t].as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    assert_eq!(ret, 0, "{}", std::io::Error::last_os_error());
}

/// What a lock holds, read the way it was written.
pub fn lock_text(lock: &Path) -> String {
    match std::fs::read_link(lock) {
        Ok(text) => text.to_string_lossy().into_owned(),
        Err(_) => std::fs::read_to_string(lock).unwrap(),
    }
}
