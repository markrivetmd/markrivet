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

/// `holding`: a worker holds the lock and the main thread exits at once.
/// `on-signal`: the same, once `go` exists. `handoff`: each worker starts a
/// successor and returns, so no thread found in one walk is sure to be there
/// in the next. The main thread exits alone, by the system call.
const HOLDER: &str = r#"
import ctypes, os, sys, threading, time
lock, mode, sys_exit, go = sys.argv[1:]
held = open(lock)
def stay():
    time.sleep(60)
def hand_over():
    time.sleep(0.001)
    threading.Thread(target=hand_over).start()
threading.Thread(target=hand_over if mode == "handoff" else stay).start()
print("ready", flush=True)
while mode == "on-signal" and not os.path.exists(go):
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
        let status = Command::new("git")
            .args(args)
            .current_dir(&self.root)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.home)
            .status()
            .unwrap();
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

    /// An unowned, stale `index.lock` and the request that clears it.
    fn locked(&self) -> Value {
        let path = self.root.join(LOCK);
        std::fs::write(&path, "").unwrap();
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

fn kept(s: &Store, holder: &Holder, case: &str, (code, out): (i32, Value)) {
    assert_eq!(code, 2, "{case}: {out}");
    assert_eq!(out["error"]["reason"], "process_unknown", "{case}: {out}");
    let expected = format!(
        "process {}: its main thread has exited while other threads run",
        holder.0.id()
    );
    let message = out["error"]["message"].as_str().unwrap();
    assert!(message.contains(&expected), "{case}: {out}");
    assert!(s.root.join(LOCK).exists(), "{case}");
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
    let index = std::fs::read(s.root.join(".git/index")).unwrap();
    let document = read(&s.root, "tracking/TRACKING_WIDGETS.md");

    let case = "main thread exited";
    let request = s.locked();
    let holder = Holder::start(&s, "holding");
    holder.main_thread_exited();
    let outcome = finish(s.spawn("commit-pending", &request, &[]));
    kept(&s, &holder, case, outcome);
    clears(&s, holder, &request, case);

    let case = "main thread exits during the look";
    let request = s.locked();
    let holder = Holder::start(&s, "on-signal");
    let point: &'static str =
        Box::leak(format!("lock_proc_look.{}", holder.0.id()).into_boxed_str());
    let pause = Pause::new(Path::new(&s.root), point);
    let clear = pause.wait_for(s.spawn("commit-pending", &request, &[pause.env()]));
    std::fs::write(s.home.join("go"), "").unwrap();
    holder.main_thread_exited();
    pause.release();
    kept(&s, &holder, case, finish(clear));
    clears(&s, holder, &request, case);

    let case = "threads hand over";
    let request = s.locked();
    let holder = Holder::start(&s, "handoff");
    holder.main_thread_exited();
    for _ in 0..5 {
        let outcome = finish(s.spawn("commit-pending", &request, &[]));
        kept(&s, &holder, case, outcome);
    }
    clears(&s, holder, &request, case);

    assert_eq!(std::fs::read(s.root.join(".git/index")).unwrap(), index);
    assert_eq!(read(&s.root, "tracking/TRACKING_WIDGETS.md"), document);
}
