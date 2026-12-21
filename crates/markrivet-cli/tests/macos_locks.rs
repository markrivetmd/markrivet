//! Clearing a stale git lock on macOS: a process that holds it open, or a git
//! working in the repository under another spelling of its path, keeps it.
#![cfg(target_os = "macos")]
mod common;
use common::*;
use serde_json::{Value, json};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// The removed-directory test's git keeps every lock while it runs, so these
/// tests take turns.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn turn() -> std::sync::MutexGuard<'static, ()> {
    TURN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct Repo {
    root: PathBuf,
    home: PathBuf,
}

impl Repo {
    fn new(name: &str) -> Repo {
        let root = project(name);
        let home = root.with_extension("home");
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let r = Repo { root, home };
        r.git(&["init", "-q", "-b", "main"]);
        r.git(&["config", "user.name", "Tester"]);
        r.git(&["config", "user.email", "tester@example.invalid"]);
        let path = r.root.join(".rivet/project.json");
        let mut config: Value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_else(|| json!({}));
        config["git"] = json!({"commit": "per-write", "on_dirty": "refuse"});
        std::fs::write(&path, config.to_string()).unwrap();
        std::fs::write(r.root.join("notes.md"), "# Plan\n").unwrap();
        r.git(&["add", "-A"]);
        r.git(&["commit", "-qm", "init"]);
        r
    }

    fn git(&self, args: &[&str]) {
        let out = git_command(&self.root, &self.home, args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    fn run(&self, cmd: &str, request: Value) -> (i32, Value) {
        let env = [
            ("HOME", self.home.display().to_string()),
            ("XDG_CONFIG_HOME", self.home.display().to_string()),
        ];
        finish(spawn(&self.root, cmd, &request, &env))
    }

    /// An unowned `.git/index.lock` old enough to clear, and the request that
    /// clears it.
    fn stale_lock(&self) -> Value {
        let path = self.root.join(".git/index.lock");
        std::fs::write(&path, "").unwrap();
        std::fs::File::open(&path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new().set_modified(
                    std::time::SystemTime::now() - std::time::Duration::from_secs(31),
                ),
            )
            .unwrap();
        let (code, status) = self.run("status", json!({}));
        assert_eq!(code, 0, "{status}");
        let lock = status["git"]["locks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["file"] == ".git/index.lock")
            .unwrap()
            .clone();
        json!({"clear_lock": ".git/index.lock", "identity": lock["identity"],
               "size": lock["size"], "quiescent": true})
    }

    fn refused(&self, request: &Value, reason: &str) {
        let (code, out) = self.run("commit-pending", request.clone());
        assert_eq!(code, 2, "{out}");
        assert_eq!(out["error"]["reason"], reason, "{out}");
        assert!(self.root.join(".git/index.lock").exists());
    }

    fn cleared(&self, request: &Value) {
        let (code, out) = self.run("commit-pending", request.clone());
        assert_eq!(code, 0, "{out}");
        assert_eq!(out["cleared"], ".git/index.lock", "{out}");
        assert!(!self.root.join(".git/index.lock").exists());
    }
}

fn stop(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
#[ignore = "run as a git's stand-in by the removed-directory test"]
fn stands_in_for_a_git() {
    std::thread::sleep(std::time::Duration::from_secs(30));
}

/// Wait until a child has opened what it was started to hold.
fn settle() {
    std::thread::sleep(std::time::Duration::from_millis(300));
}

#[test]
fn a_process_holding_the_lock_open_keeps_it() {
    let _turn = turn();
    let r = Repo::new("macos-lock-held");
    let request = r.stale_lock();
    let holder = Command::new("sh")
        .args(["-c", "exec 3<.git/index.lock; exec sleep 30"])
        .current_dir(&r.root)
        .spawn()
        .unwrap();
    settle();
    r.refused(&request, "lock_in_use");
    stop(holder);
    r.cleared(&request);
}

/// A git outside the repository that names it, through the firmlinked spelling
/// of its path (`/System/Volumes/Data/...`) or a relative `-C`.
#[test]
fn a_git_naming_the_repository_by_another_spelling_keeps_the_lock() {
    let _turn = turn();
    let r = Repo::new("macos-lock-git");
    let request = r.stale_lock();
    let data = Path::new("/System/Volumes/Data").join(r.root.strip_prefix("/").unwrap());
    let mut spellings = vec![(
        "/".to_string(),
        vec!["-C".to_string(), r.root.display().to_string()],
    )];
    if data.join(".git").is_dir() {
        spellings.push((
            "/".into(),
            vec![format!("--git-dir={}", data.join(".git").display())],
        ));
    } else {
        eprintln!("note: no firmlinked spelling of {}", r.root.display());
    }
    let parent = r.root.parent().unwrap();
    spellings.push((
        parent.display().to_string(),
        vec![
            "-C".into(),
            r.root.file_name().unwrap().to_string_lossy().into(),
        ],
    ));
    for (cwd, args) in spellings {
        // `cat-file --batch` waits on its input, so it stays running.
        let git = Command::new("git")
            .args(&args)
            .args(["cat-file", "--batch"])
            .current_dir(&cwd)
            .env("HOME", &r.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        settle();
        r.refused(&request, "live_git_process");
        stop(git);
    }
    r.cleared(&request);
}

/// A git whose working directory is removed under it is still somewhere: the
/// lock stays until it ends. Real git moves to the top of its repository, so
/// this test binary, started under a git's name, stays in `sub` in its place.
/// (An Apple binary such as `sleep` would not do: macOS hides a protected
/// process's environment, and the scan keeps every lock for a git it cannot
/// read.)
#[test]
fn a_git_whose_working_directory_was_removed_keeps_the_lock() {
    let _turn = turn();
    let r = Repo::new("macos-lock-gone-cwd");
    let request = r.stale_lock();
    let sub = r.root.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let git = Command::new(std::env::current_exe().unwrap())
        .arg0("git-fixture")
        .args(["--exact", "stands_in_for_a_git", "--ignored"])
        .current_dir(&sub)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    settle();
    // Inside the repository by its working directory alone.
    r.refused(&request, "live_git_process");
    std::fs::remove_dir(&sub).unwrap();
    let (code, out) = r.run("commit-pending", request.clone());
    assert_eq!(code, 2, "{out}");
    assert_eq!(out["error"]["reason"], "process_unknown", "{out}");
    assert!(r.root.join(".git/index.lock").exists());
    stop(git);
    r.cleared(&request);
}

/// A process whose program was deleted while it runs, as an application that
/// updates itself leaves one, has no path. It is judged by the name it was
/// started under: a git keeps the lock, and anything else does not.
#[test]
fn a_process_whose_program_was_deleted_is_judged_by_its_name() {
    let _turn = turn();
    let r = Repo::new("macos-lock-gone-program");
    let request = r.stale_lock();
    // `argv[0]` never names git here, so the program's own name decides.
    for (name, argv0, keeps) in [("git", "helper", true), ("helper", "helper", false)] {
        let program = r.home.join(name);
        std::fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
        let child = Command::new(&program)
            .arg0(argv0)
            .args(["--exact", "stands_in_for_a_git", "--ignored"])
            .current_dir(&r.root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        settle();
        std::fs::remove_file(&program).unwrap();
        if keeps {
            r.refused(&request, "live_git_process");
        } else {
            r.cleared(&request);
        }
        stop(child);
    }
}
