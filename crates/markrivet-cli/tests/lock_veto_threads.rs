//! A process whose main thread has exited while other threads run keeps every
//! git lock on the machine, whatever it holds: `/proc/<pid>` no longer shows
//! what those threads have open, and no other thread is inspected.
//!
//! These cases make such processes, so they are a test binary of their own,
//! which `cargo test` runs apart from the others, and one test, so that one
//! such process exists at a time.
mod common;
use common::*;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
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
}

impl Store {
    fn new(name: &str) -> Store {
        let root = project(name);
        let home = root.with_extension("home");
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let s = Store { root, home };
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
fn a_process_without_its_main_thread_keeps_the_lock() {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping: the lock holders need python3");
        return;
    }
    let s = Store::new("veto-threads");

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
    recovery_fixture_waits_for_an_exited_leaders_worker();
}

/// A successful fixture waits out an overlapping process probe without
/// bypassing the veto or changing the lock identity it originally observed.
fn recovery_fixture_waits_for_an_exited_leaders_worker() {
    let s = Store::new("fixture-quiescence");
    std::fs::write(s.root.join(".rivet/lock"), "").unwrap();
    let request = s.locked();
    let holder = Holder::start(&s, "lingering");
    holder.main_thread_exited();
    let before = s.bytes();
    let mut attempts = 0;
    let (code, out) = recover_when_quiescent(&s.root, &request, || {
        attempts += 1;
        let outcome = finish(s.spawn("commit-pending", &request, &[]));
        if attempts == 1 {
            refused(&holder, "fixture first attempt", outcome.clone());
            assert_eq!(s.bytes(), before);
            std::fs::write(s.home.join("go"), "").unwrap();
        }
        outcome
    });
    assert!(attempts >= 2, "the fixture must first see the veto");
    assert_eq!(code, 0, "{out}");
    assert_eq!(out["cleared"], LOCK, "{out}");
    assert!(!s.root.join(LOCK).exists());
    drop(holder);
}
