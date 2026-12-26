//! A process whose main thread has exited while other threads run keeps every
//! git lock on the machine, whatever it holds: `/proc/<pid>` no longer shows
//! what those threads have open, and no other thread is inspected. So does a git
//! that cannot be placed, below two directories that may not be searched or below
//! one that a mount made since covers. A git whose directory is moved
//! or deleted can refuse any clear whose scan is looking at it then.
//!
//! These cases make such processes, so they are a test binary of their own,
//! which `cargo test` runs apart from the others, and one test, so that one
//! such process exists at a time. Another checkout's tests see them too, so the
//! test runs alone against those that clear a lock (`scan::alone`).
#![cfg(target_os = "linux")]
mod common;
use common::*;
use serde_json::{Value, json};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

const LOCK: &str = ".git/index.lock";
const DOCS: &str = "tracking/TRACKING_DOCS.md";

/// `holding`: a worker holds the lock and the main thread exits at once.
/// `on-signal`: the same, once `go` exists. `lingering`: as `holding`, and
/// the worker ends the whole process 0.6 s after `go` exists. `handoff`: each
/// worker starts a successor and returns, so no thread found in one walk is
/// sure to be there in the next. The main thread exits alone, by the system
/// call. Each ends by itself after a minute, should the test be killed and
/// leave it.
const HOLDER: &str = r#"
import ctypes, os, sys, threading, time
lock, mode, sys_exit, go = sys.argv[1:]
held = open(lock)
until = time.monotonic() + 60
def stay():
    time.sleep(60)
def hand_over():
    if time.monotonic() > until:
        os._exit(0)
    time.sleep(0.001)
    threading.Thread(target=hand_over).start()
def linger():
    while not os.path.exists(go):
        if time.monotonic() > until:
            os._exit(0)
        time.sleep(0.005)
    time.sleep(0.6)
    os._exit(0)
threading.Thread(target={"handoff": hand_over, "lingering": linger}.get(mode, stay)).start()
print("ready", flush=True)
while mode == "on-signal" and not os.path.exists(go):
    if time.monotonic() > until:
        os._exit(0)
    time.sleep(0.005)
ctypes.CDLL(None).syscall(int(sys_exit), 0)
"#;

struct Store {
    root: PathBuf,
    home: PathBuf,
    alone: Rc<File>,
}

impl Store {
    fn new(name: &str, alone: &Rc<File>) -> Store {
        let root = project(name);
        let home = root.with_extension("home");
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let s = Store {
            root,
            home,
            alone: alone.clone(),
        };
        let path = s.root.join(".rivet/project.json");
        let mut config: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        config["git"] = json!({"commit": "per-write", "on_dirty": "refuse"});
        std::fs::write(&path, serde_json::to_string_pretty(&config).unwrap()).unwrap();
        s.git(&["init", "-q", "-b", "main"]);
        s.git(&["config", "user.name", "Tester"]);
        s.git(&["config", "user.email", "tester@example.invalid"]);
        s.git(&["add", "-A"]);
        s.git(&["commit", "-qm", "init"]);
        s
    }

    fn git(&self, args: &[&str]) {
        let status = git_command(&self.root, &self.home, args).status().unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn vars(&self) -> [(&'static str, String); 2] {
        [
            ("HOME", self.home.display().to_string()),
            ("XDG_CONFIG_HOME", self.home.display().to_string()),
        ]
    }

    fn spawn(&self, cmd: &str, request: &Value, extra: &[(&'static str, String)]) -> Child {
        let mut vars = self.vars().to_vec();
        vars.extend_from_slice(extra);
        spawn(&self.root, cmd, request, &vars)
    }

    /// Everything a refused clear must leave as it was: the lock, the index,
    /// both trackers and HEAD.
    fn bytes(&self) -> Vec<Vec<u8>> {
        let head = git_command(&self.root, &self.home, &["rev-parse", "HEAD"])
            .output()
            .unwrap();
        assert!(head.status.success(), "{head:?}");
        [LOCK, ".git/index", WIDGETS, DOCS]
            .iter()
            .map(|path| std::fs::read(self.root.join(path)).unwrap())
            .chain([head.stdout])
            .collect()
    }

    /// The clear is refused, naming the holder, and changes nothing.
    fn kept(&self, request: &Value, holder: &Holder, case: &str) {
        let before = self.bytes();
        let outcome = finish(self.spawn("commit-pending", request, &[]));
        refused(holder, case, outcome);
        assert_eq!(self.bytes(), before, "{case}");
    }

    /// An unowned, stale `index.lock` and the request that clears it.
    fn locked(&self) -> Value {
        let path = self.root.join(LOCK);
        std::fs::write(&path, "held\n").unwrap();
        std::fs::File::open(&path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(31)),
            )
            .unwrap();
        let (code, status) = finish(self.spawn("status", &json!({}), &[]));
        assert_eq!(code, 0, "{status}");
        let lock = status["git"]["locks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["file"] == LOCK)
            .unwrap();
        json!({"clear_lock": LOCK, "identity": lock["identity"], "size": lock["size"], "quiescent": true})
    }
}

struct Holder(Child);

impl Holder {
    fn start(s: &Store, mode: &str) -> Holder {
        let go = s.home.join("go");
        let _ = std::fs::remove_file(&go);
        let mut child = Command::new("python3")
            .args(["-I", "-c", HOLDER])
            .arg(s.root.join(LOCK))
            .arg(mode)
            .arg(libc::SYS_exit.to_string())
            .arg(go)
            // Never read: it keeps other tests off for as long as this runs.
            .stdin(s.alone.try_clone().unwrap())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line, "ready\n", "{mode}");
        Holder(child)
    }

    fn main_thread_exited(&self) {
        let path = format!("/proc/{}/stat", self.0.id());
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let stat = std::fs::read_to_string(&path).unwrap();
            if stat
                .rsplit_once(") ")
                .is_some_and(|(_, r)| r.starts_with('Z'))
            {
                return;
            }
            assert!(Instant::now() < deadline, "{stat}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn refused(holder: &Holder, case: &str, (code, out): (i32, Value)) {
    assert_eq!(code, 2, "{case}: {out}");
    assert_eq!(out["error"]["reason"], "process_unknown", "{case}: {out}");
    let expected = format!(
        "process {}: its main thread has exited while other threads run",
        holder.0.id()
    );
    let message = out["error"]["message"].as_str().unwrap();
    assert!(message.contains(&expected), "{case}: {out}");
}

/// Once the holder is gone the same request clears the lock.
fn clears(s: &Store, holder: Holder, request: &Value, case: &str) {
    drop(holder);
    let (code, out) = finish(s.spawn("commit-pending", request, &[]));
    assert_eq!(code, 0, "{case}: {out}");
    assert!(!s.root.join(LOCK).exists(), "{case}");
}

#[test]
fn a_process_that_cannot_be_judged_keeps_the_lock() {
    let alone = Rc::new(scan::alone());
    a_git_below_two_unsearchable_directories_keeps_the_lock(&alone);
    a_git_below_a_directory_covered_since_keeps_the_lock(&alone);
    a_git_moved_while_it_is_placed_keeps_the_lock(&alone);
    a_symlink_in_a_gits_place_does_not_lead_back_to_it(&alone);
    a_repository_replaced_while_a_git_is_placed_keeps_its_lock(&alone);
    a_git_whose_directory_was_deleted_is_placed(&alone);
    a_process_without_its_main_thread_keeps_the_lock(&alone);
}

/// What lies between the two is seen neither from the git's side nor from the
/// top, and the repository could be there.
fn a_git_below_two_unsearchable_directories_keeps_the_lock(alone: &Rc<File>) {
    let s = Store::new("veto-unsearchable-twice", alone);
    let request = s.locked();
    let cwd = s.home.join("outer/inner/cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    let mut command = Command::new(idle(&s));
    command.args(IDLE).current_dir(&cwd);
    let git = ready(&s, command);
    // Opened again from the outside in: locals are dropped last first.
    let inner = Shut::new(s.home.join("outer/inner"));
    let outer = Shut::new(s.home.join("outer"));
    if std::fs::metadata(&cwd).is_ok() {
        eprintln!("skipped: this user may search any directory");
        return;
    }
    unplaced(&s, &request, &git, "two directories");
    drop(outer);
    drop(inner);
    clears(&s, git, &request, "two directories");
}

/// From below the cover `..` leads into it, past the repository.
fn a_git_below_a_directory_covered_since_keeps_the_lock(alone: &Rc<File>) {
    let s = Store::new("veto-covered", alone);
    if !namespace::binds(&s.root) {
        return;
    }
    let request = s.locked();
    let cover = r#"cd "$1/tracking" && mount --bind "$2" "$1" && shift 2 && exec "$@""#;
    let mut command = namespace::command(cover, &[&s.root, &s.home, &idle(&s)]);
    command.args(IDLE);
    let git = ready(&s, command);
    let cwd = std::fs::read_link(format!("/proc/{}/cwd", git.0.id())).unwrap();
    assert_eq!(cwd, s.root.join("tracking"));
    unplaced(&s, &request, &git, "covered");
    clears(&s, git, &request, "covered");
}

/// The clear is refused as [`unplaced`], for `why`, when `meanwhile` runs while
/// the scan is paused at `point` for `git`. `after` puts back what it took.
fn unplaced_by(
    s: &Store,
    request: &Value,
    git: &Holder,
    (point, what, why): (&str, &str, &str),
    meanwhile: impl FnOnce(),
    after: impl FnOnce(),
) {
    let before = s.bytes();
    let (code, out) = paused(s, request, git, point, meanwhile);
    after();
    assert_eq!(code, 2, "{why}: {out}");
    assert_eq!(out["error"]["reason"], "process_unknown", "{why}: {out}");
    let message = out["error"]["message"].as_str().unwrap();
    let named = format!("process {} {what}: {why}", git.0.id());
    assert!(message.contains(&named), "{why}: {out}");
    assert_eq!(s.bytes(), before, "{why}");
}

fn paused(
    s: &Store,
    request: &Value,
    git: &Holder,
    point: &str,
    meanwhile: impl FnOnce(),
) -> (i32, Value) {
    let point = Box::leak(format!("{point}.{}", git.0.id()).into_boxed_str());
    let pause = Pause::new(&s.root, point);
    let clear = pause.wait_for(s.spawn("commit-pending", request, &[pause.env()]));
    meanwhile();
    pause.release();
    finish(clear)
}

/// The clear is refused for a git that works here.
fn works_here(s: &Store, request: &Value, case: &str) {
    let before = s.bytes();
    let (code, out) = finish(s.spawn("commit-pending", request, &[]));
    assert_eq!(code, 2, "{case}: {out}");
    assert_eq!(out["error"]["reason"], "live_git_process", "{case}: {out}");
    assert_eq!(s.bytes(), before, "{case}");
}

fn standing(s: &Store, cwd: &Path, args: &[&str], env: &[(&str, &Path)]) -> Holder {
    use std::os::unix::process::CommandExt;
    let mut command = Command::new("sh");
    // No path, so nothing but `args` and `env` names a place.
    command.arg0("git").args(IDLE).arg("sh").args(args);
    command.envs(env.iter().copied()).current_dir(cwd);
    ready(s, command)
}

const MOVED: &str = "it was renamed or deleted during the scan";

fn a_git_moved_while_it_is_placed_keeps_the_lock(alone: &Rc<File>) {
    let s = Store::new("veto-moved", alone);
    let request = s.locked();
    let mv = |from: PathBuf, to: PathBuf| std::fs::rename(from, to).unwrap();
    std::fs::create_dir(s.root.join("z")).unwrap();
    let x = s.root.join("a/x");
    let shown = x.display().to_string();
    let work_tree = format!("--work-tree={shown}");
    // From `/` the walk of the working directory takes no step.
    let top = Path::new("/");
    for (cwd, args, what) in [
        (x.as_path(), &[][..], "cwd"),
        (top, &["-C", &shown], "path"),
        (top, &[&work_tree], "path"),
    ] {
        std::fs::create_dir_all(&x).unwrap();
        let git = standing(&s, cwd, args, &[]);
        unplaced_by(
            &s,
            &request,
            &git,
            ("lock_proc_climbed", what, MOVED),
            // The walk has reached `a`, which leaves the repository without `x`.
            || {
                mv(x.clone(), s.root.join("z/x"));
                mv(s.root.join("a"), s.home.join("a"));
            },
            || {},
        );
        if what == "cwd" {
            works_here(&s, &request, "a retry");
        }
        drop(git);
        std::fs::remove_dir(s.root.join("z/x")).unwrap();
        std::fs::remove_dir(s.home.join("a")).unwrap();
    }

    // One that never was in the repository refuses that clear and no other.
    std::fs::create_dir_all(s.home.join("b/x")).unwrap();
    let git = standing(&s, &s.home.join("b/x"), &[], &[]);
    unplaced_by(
        &s,
        &request,
        &git,
        ("lock_proc_climbed", "cwd", MOVED),
        || mv(s.home.join("b/x"), s.home.join("x")),
        || {},
    );
    for case in ["a retry, elsewhere", "nobody moved it"] {
        let request = s.locked();
        let (code, out) = paused(&s, &request, &git, "lock_proc_climbed", || {});
        assert_eq!(code, 0, "{case}: {out}");
        assert!(!s.root.join(LOCK).exists(), "{case}");
    }
}

/// Without a way up by `..`, a place's parent is found by path. The repository
/// is moved aside before that, and at its old path a symlink leads to the place.
fn a_symlink_in_a_gits_place_does_not_lead_back_to_it(alone: &Rc<File>) {
    let s = Store::new("veto-symlinked-back", alone);
    let request = s.locked();
    let aside = s.home.join("aside");
    let replace = |name: &str| {
        std::fs::rename(&s.root, &aside).unwrap();
        std::fs::create_dir(&s.root).unwrap();
        std::os::unix::fs::symlink(aside.join(name), s.root.join(name)).unwrap();
    };
    let restore = || {
        std::fs::remove_dir_all(&s.root).unwrap();
        std::fs::rename(&aside, &s.root).unwrap();
    };
    // A file has no `..`.
    let page = s.root.join("page.txt");
    std::fs::write(&page, "page\n").unwrap();
    let git = standing(&s, Path::new("/"), &[], &[("GIT_DIR", &page)]);
    works_here(&s, &request, "a file");
    unplaced_by(
        &s,
        &request,
        &git,
        ("lock_proc_above_read", "path", "its path leads elsewhere"),
        || replace("page.txt"),
        restore,
    );
    // Its directory gone, the file is not a name for nothing.
    unplaced_by(
        &s,
        &request,
        &git,
        ("lock_proc_above_read", "path", "No such file"),
        || std::fs::rename(&s.root, &aside).unwrap(),
        || std::fs::rename(&aside, &s.root).unwrap(),
    );
    drop(git);

    // Nor does `..` lead out of a directory that may not be searched.
    let shut = s.root.join("shut");
    std::fs::create_dir(&shut).unwrap();
    let git = standing(&s, &shut, &[], &[]);
    let shut = Shut::new(shut);
    if std::fs::metadata(shut.0.join(".")).is_ok() {
        eprintln!("skipped: this user may search any directory");
        return;
    }
    unplaced_by(
        &s,
        &request,
        &git,
        ("lock_proc_above_read", "cwd", "Permission denied"),
        || replace("shut"),
        restore,
    );
    drop(shut);
    clears(&s, git, &request, "symlinked back");
}

fn a_repository_replaced_while_a_git_is_placed_keeps_its_lock(alone: &Rc<File>) {
    let s = Store::new("veto-replaced-root", alone);
    let request = s.locked();
    // Its parent is the root, and `..` does not lead there.
    let shut = s.root.join("shut");
    std::fs::create_dir(&shut).unwrap();
    let git = standing(&s, &shut, &[], &[]);
    let shut = Shut::new(shut);
    if std::fs::metadata(shut.0.join(".")).is_ok() {
        eprintln!("skipped: this user may search any directory");
        return;
    }
    let before = s.bytes();
    let aside = s.home.join("aside");
    let (code, out) = paused(&s, &request, &git, "lock_proc_above_held", || {
        std::fs::rename(&s.root, &aside).unwrap();
        std::fs::create_dir(&s.root).unwrap();
    });
    std::fs::remove_dir(&s.root).unwrap();
    std::fs::rename(&aside, &s.root).unwrap();
    assert_eq!(code, 2, "{out}");
    assert_eq!(out["error"]["reason"], "live_git_process", "{out}");
    assert_eq!(s.bytes(), before);
    drop(shut);
    clears(&s, git, &request, "replaced");
}

fn a_git_whose_directory_was_deleted_is_placed(alone: &Rc<File>) {
    let s = Store::new("veto-deleted-cwd", alone);
    let request = s.locked();
    for (dir, inside) in [
        (s.root.join("gone/deep"), true),
        (s.home.join("gone"), false),
    ] {
        std::fs::create_dir_all(&dir).unwrap();
        let _git = standing(&s, &dir, &[], &[]);
        std::fs::remove_dir_all(&dir).unwrap();
        if inside {
            works_here(&s, &request, "deleted, in the repository");
        } else {
            let (code, out) = finish(s.spawn("commit-pending", &request, &[]));
            assert_eq!(code, 0, "deleted, elsewhere: {out}");
        }
    }
}

/// A git by its `argv[0]`: a shell, which with [`IDLE`] waits on its stdin.
fn idle(s: &Store) -> PathBuf {
    let program = s.home.join("git");
    if !program.exists() {
        std::os::unix::fs::symlink("/bin/sh", &program).unwrap();
    }
    program
}

const IDLE: [&str; 2] = ["-c", "echo ready; read line"];

fn ready(s: &Store, mut command: Command) -> Holder {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // Never written: it keeps other tests off for as long as this runs.
        .stderr(s.alone.try_clone().unwrap())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "ready\n");
    Holder(child)
}

/// The clear is refused, naming the git whose directory cannot be placed, and
/// changes nothing.
fn unplaced(s: &Store, request: &Value, git: &Holder, case: &str) {
    let before = s.bytes();
    let (code, out) = finish(s.spawn("commit-pending", request, &[]));
    assert_eq!(code, 2, "{case}: {out}");
    assert_eq!(out["error"]["reason"], "process_unknown", "{case}: {out}");
    let message = out["error"]["message"].as_str().unwrap();
    let named = format!("process {} cwd: ", git.0.id());
    assert!(message.contains(&named), "{case}: {out}");
    assert_eq!(s.bytes(), before, "{case}");
}

fn a_process_without_its_main_thread_keeps_the_lock(alone: &Rc<File>) {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping: the lock holders need python3");
        return;
    }
    let s = Store::new("veto-threads", alone);

    let case = "main thread exited";
    let request = s.locked();
    let holder = Holder::start(&s, "holding");
    holder.main_thread_exited();
    let started = Instant::now();
    s.kept(&request, &holder, case);
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_secs(2),
        "{case}: refused after {waited:?}"
    );
    clears(&s, holder, &request, case);

    // Exiting for longer than a hundred looks a millisecond apart, the
    // earlier bound, and less than the time limit: the clear waits it out.
    // The pause is at the second look, so the first has found the process
    // exiting before its 0.6 s start, and the clock starts before them.
    let case = "process ends while it is looked at again";
    let request = s.locked();
    let holder = Holder::start(&s, "lingering");
    holder.main_thread_exited();
    let point: &'static str =
        Box::leak(format!("lock_proc_look.{}@2", holder.0.id()).into_boxed_str());
    let pause = Pause::new(Path::new(&s.root), point);
    let clear = pause.wait_for(s.spawn("commit-pending", &request, &[pause.env()]));
    let started = Instant::now();
    std::fs::write(s.home.join("go"), "").unwrap();
    pause.release();
    let (code, out) = finish(clear);
    let waited = started.elapsed();
    assert_eq!(code, 0, "{case}: {out}");
    assert!(!s.root.join(LOCK).exists(), "{case}");
    assert!(
        waited >= Duration::from_millis(500),
        "{case}: cleared after {waited:?}"
    );
    drop(holder);

    let case = "main thread exits during the look";
    let request = s.locked();
    let holder = Holder::start(&s, "on-signal");
    let point: &'static str =
        Box::leak(format!("lock_proc_look.{}", holder.0.id()).into_boxed_str());
    let pause = Pause::new(Path::new(&s.root), point);
    let before = s.bytes();
    let clear = pause.wait_for(s.spawn("commit-pending", &request, &[pause.env()]));
    std::fs::write(s.home.join("go"), "").unwrap();
    holder.main_thread_exited();
    pause.release();
    refused(&holder, case, finish(clear));
    assert_eq!(s.bytes(), before, "{case}");
    clears(&s, holder, &request, case);

    let case = "threads hand over";
    let request = s.locked();
    let holder = Holder::start(&s, "handoff");
    holder.main_thread_exited();
    for _ in 0..5 {
        s.kept(&request, &holder, case);
    }
    clears(&s, holder, &request, case);
    recovery_fixture_waits_for_an_exited_leaders_worker(alone);
}

/// Both detailed and opaque fence refusals retain the original identity and
/// target bytes until the leader's remaining worker exits.
fn recovery_fixture_waits_for_an_exited_leaders_worker(alone: &Rc<File>) {
    for paired in [false, true] {
        let name = if paired {
            "fixture-pair-quiescence"
        } else {
            "fixture-quiescence"
        };
        let s = Store::new(name, alone);
        std::fs::write(s.root.join(".rivet/lock"), "").unwrap();
        let pending;
        let request = if paired {
            std::fs::write(
                s.root.join("pair-a.md"),
                "# Source\n\n- [ ] Payload <!-- stay:pairUnit -->\n",
            )
            .unwrap();
            std::fs::write(s.root.join("pair-b.md"), "# Destination\n\n").unwrap();
            s.git(&["add", "pair-a.md", "pair-b.md"]);
            s.git(&["commit", "-qm", "pair fixture"]);
            let pause = Pause::new(&s.root, "move_destination_replaced");
            let mut writer = pause.wait_for(s.spawn("__test-pair", &json!({}), &[pause.env()]));
            writer.kill().unwrap();
            writer.wait().unwrap();
            let records: Vec<_> = std::fs::read_dir(s.root.join(".rivet/pending"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| {
                    path.extension()
                        .is_some_and(|extension| extension == "json")
                })
                .collect();
            assert_eq!(records.len(), 1);
            pending = records[0].clone();
            let record: Value = serde_json::from_slice(&std::fs::read(&pending).unwrap()).unwrap();
            let project = markrivet_core::fs::Project::open(&s.root).unwrap();
            let locks = markrivet_core::git::list_locks(&project, None).unwrap();
            let lock = locks.iter().find(|lock| lock.file == LOCK).unwrap();
            json!({"clear_lock":LOCK,"identity":lock.identity,"op":record["op"]})
        } else {
            pending = s.root.join("unused");
            s.locked()
        };
        let pair_bytes: Vec<_> = ["pair-a.md", "pair-b.md"]
            .iter()
            .map(|path| std::fs::read(s.root.join(path)).ok())
            .collect();
        if paired {
            for changed_identity in [true, false] {
                let before = fixture_bytes(&s.root);
                let mut refused_request = request.clone();
                let live = if changed_identity {
                    refused_request["identity"] = json!("synthetic-wrong-identity");
                    None
                } else {
                    Some(Holder::start(&s, "on-signal"))
                };
                let mut attempts = 0;
                let (code, out) = recover_when_quiescent(&s.root, &refused_request, || {
                    attempts += 1;
                    finish(s.spawn("commit-pending", &refused_request, &[]))
                });
                assert_eq!(code, 2, "{out}");
                assert_eq!(out["error"]["code"], "clear_lock_refused");
                assert_eq!(
                    out["error"]["message"],
                    "fence identity changed or lock has a veto"
                );
                assert_eq!(
                    attempts, 1,
                    "identity changes and live holders are not transient: {out}"
                );
                assert!(
                    fixture_bytes(&s.root) == before,
                    "refused waiver changed bytes"
                );
                drop(live);
            }
        }
        let holder = Holder::start(&s, "lingering");
        holder.main_thread_exited();
        let before = s.bytes();
        let mut attempts = 0;
        let (code, out) = recover_when_quiescent(&s.root, &request, || {
            attempts += 1;
            let outcome = finish(s.spawn("commit-pending", &request, &[]));
            if paired && attempts == 2 {
                // The first refusal established the exited-leader veto. End
                // it between the second CLI refusal and fixture inspection.
                assert_eq!(outcome.0, 2, "{outcome:?}");
                std::fs::write(s.home.join("go"), "").unwrap();
            }
            if attempts == 1 {
                if paired {
                    assert_eq!(outcome.0, 2, "{outcome:?}");
                    assert_eq!(outcome.1["error"]["code"], "clear_lock_refused");
                    assert_eq!(
                        outcome.1["error"]["message"],
                        "fence identity changed or lock has a veto"
                    );
                } else {
                    refused(&holder, "fixture first attempt", outcome.clone());
                    std::fs::write(s.home.join("go"), "").unwrap();
                }
                assert_eq!(s.bytes(), before);
            }
            outcome
        });
        assert!(
            attempts >= if paired { 3 } else { 2 },
            "the fixture must observe the veto and its resolution"
        );
        assert_eq!(code, 0, "{out}");
        if paired {
            let record: Value = serde_json::from_slice(&std::fs::read(pending).unwrap()).unwrap();
            assert_eq!(record["fence_waived"], true, "{out}");
        } else {
            assert_eq!(out["cleared"], LOCK, "{out}");
        }
        assert!(!s.root.join(LOCK).exists());
        assert_eq!(
            ["pair-a.md", "pair-b.md"]
                .iter()
                .map(|path| std::fs::read(s.root.join(path)).ok())
                .collect::<Vec<_>>(),
            pair_bytes
        );
        drop(holder);
    }
}
