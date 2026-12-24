//! Runs the example host, so the library surface it uses keeps working.
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "../../../crates/test-support/mod.rs"]
mod test_support;

const BEFORE: &str = "# Notes\n\n## Log\n\n- first\n\n## Other\n\nkept  \n";

struct Fixture {
    root: PathBuf,
    home: PathBuf,
}

impl Fixture {
    /// A repository with one commit, whose project commits every write.
    fn new(name: &str) -> Self {
        let scratch = test_support::scratch(name);
        let f = Fixture {
            root: scratch.join("project"),
            home: scratch.join("home"),
        };
        std::fs::create_dir_all(f.root.join(".rivet")).unwrap();
        std::fs::create_dir(&f.home).unwrap();
        std::fs::write(
            f.root.join(".rivet/project.json"),
            r#"{"collections": {}, "git": {"commit": "per-write"}}"#,
        )
        .unwrap();
        std::fs::write(
            f.root.join(".rivet/.gitignore"),
            "/lock\n/seq\n/pending/\n/commits.jsonl\n",
        )
        .unwrap();
        std::fs::write(f.root.join("notes.md"), BEFORE).unwrap();
        f.git(&["init", "-q", "-b", "main"]);
        f.git(&["config", "user.name", "Example Host"]);
        f.git(&["config", "user.email", "host@example.invalid"]);
        f.git(&["add", "."]);
        f.git(&["commit", "-qm", "Start"]);
        f
    }

    fn git(&self, args: &[&str]) -> String {
        let out = test_support::git(&self.root, &self.home, args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn host(&self, heading: &str, markdown: &str) -> (i32, Value) {
        let out = Command::new(env!("CARGO_BIN_EXE_markrivet-example-host"))
            .arg(&self.root)
            .args(["notes.md", heading, markdown])
            .current_dir(Path::new("/"))
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.home)
            .output()
            .unwrap();
        let body = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{out:?}"));
        (out.status.code().unwrap(), body)
    }

    fn notes(&self) -> String {
        std::fs::read_to_string(self.root.join("notes.md")).unwrap()
    }
}

#[test]
fn a_host_commits_a_write_through_the_library() {
    let f = Fixture::new("host-commit");
    let (exit, body) = f.host("Log", "A paragraph.");
    assert_eq!(exit, 0, "{body}");
    assert_eq!(body["status"], "applied", "{body}");
    assert_eq!(body["commit"]["status"], "committed", "{body}");

    let after = BEFORE.replace("- first\n\n", "- first\n\nA paragraph.\n\n");
    assert_eq!(f.notes(), after);
    assert_eq!(f.git(&["show", "HEAD:notes.md"]), after);
    assert_eq!(
        f.git(&["rev-parse", "HEAD"]).trim(),
        body["commit"]["sha"].as_str().unwrap()
    );
    assert_eq!(
        f.git(&["log", "--format=%s"]),
        "Append to Log\nStart\n",
        "one new commit, with the host's message"
    );
    assert_eq!(
        f.git(&["diff", "--name-only", "HEAD^", "HEAD"]),
        "notes.md\n"
    );
    assert_eq!(f.git(&["status", "--porcelain"]), "");
    let pending = std::fs::read_dir(f.root.join(".rivet/pending")).unwrap();
    assert_eq!(pending.count(), 0, "no record waits for recovery");
}

#[test]
fn a_refusal_reaches_the_host_as_a_response() {
    let f = Fixture::new("host-refusal");
    let head = f.git(&["rev-parse", "HEAD"]);
    let (exit, body) = f.host("Missing", "A paragraph.");
    assert_eq!(exit, 2, "{body}");
    assert_eq!(body["error"]["code"], "missing_selector", "{body}");
    assert_eq!(f.notes(), BEFORE);
    assert_eq!(f.git(&["rev-parse", "HEAD"]), head);
}

#[test]
fn an_argument_that_is_not_utf8_is_refused_not_dropped() {
    use std::os::unix::ffi::OsStrExt;
    let f = Fixture::new("host-arguments");
    let out = Command::new(env!("CARGO_BIN_EXE_markrivet-example-host"))
        .arg(&f.root)
        .args(["notes.md", "Log"])
        .arg(std::ffi::OsStr::from_bytes(b"\xff"))
        .arg("replacement")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(f.notes(), BEFORE);
}
