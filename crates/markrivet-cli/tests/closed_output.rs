//! What the process reports when its stdout or stderr cannot take the output.
mod common;
use common::*;
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Output, Stdio};

const NOTE: &str = "The reader left before this answer arrived.";

/// A pipe whose reading end is already closed.
fn closed_pipe() -> Stdio {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    writer.into()
}

fn run(args: &[&str], request: &[u8], stdout: Stdio, stderr: Stdio, fault: &str) -> Output {
    let mut command = raw_command();
    command.args(args).stdin(Stdio::piped());
    if !fault.is_empty() {
        command.env("RIVET_TEST_FAULT", fault);
    }
    let mut child = command.stdout(stdout).stderr(stderr).spawn().unwrap();
    // The parent's copies go first, so the child holds the only ends left.
    drop(command);
    send_request(&mut child, request);
    child.wait_with_output().unwrap()
}

/// The status and stderr of one command on `root`.
fn on(root: &Path, cmd: &str, request: &Value, stdout: Stdio, fault: &str) -> (i32, String) {
    let args = ["--root", root.to_str().unwrap(), cmd];
    let request = request.to_string();
    let out = run(&args, request.as_bytes(), stdout, Stdio::piped(), fault);
    let stderr = String::from_utf8(out.stderr).unwrap();
    (out.status.code().unwrap(), stderr)
}

fn append(root: &Path) -> Value {
    let select = json!({"kind": "heading_path", "path": ["Notes"]});
    let (code, notes) = rivet(root, "get", json!({"path": WIDGETS, "select": select}));
    assert_eq!(code, 0, "{notes}");
    json!({"path": WIDGETS, "select": select, "guard": notes["revision"], "content": NOTE})
}

fn holds_note(root: &Path) -> bool {
    read(root, WIDGETS).contains(NOTE)
}

#[test]
fn a_reader_that_closed_the_pipe_leaves_the_response_its_status() {
    let root = project("closed-pipe");
    let request = append(&root);
    let quiet = |status: i32| (status, String::new());

    // A write that lands.
    assert_eq!(on(&root, "append", &request, closed_pipe(), ""), quiet(0));
    assert!(holds_note(&root));
    // Its replay, refused on the guard the write moved.
    let after = read(&root, WIDGETS);
    assert_eq!(on(&root, "append", &request, closed_pipe(), ""), quiet(2));
    assert_eq!(read(&root, WIDGETS), after);
    // An unusable request.
    assert_eq!(on(&root, "append", &json!([]), closed_pipe(), ""), quiet(1));

    // A write that is visible but may not be durable.
    let root = project("closed-pipe-uncertain");
    let request = append(&root);
    let faulted = on(&root, "append", &request, closed_pipe(), "dir_sync");
    assert_eq!(faulted, quiet(3));
    assert!(holds_note(&root));
}

#[test]
fn help_and_version_survive_a_closed_pipe() {
    for flag in ["--help", "--version"] {
        let out = run(&[flag], b"", closed_pipe(), Stdio::piped(), "");
        assert_eq!(out.status.code(), Some(0), "{flag}");
        assert!(out.stderr.is_empty(), "{flag}: {:?}", out.stderr);
    }
}

#[test]
fn a_usage_error_keeps_its_status_when_stderr_is_closed() {
    let out = run(&["--unknown"], b"", Stdio::piped(), closed_pipe(), "");
    assert_eq!(out.status.code(), Some(1));
}

#[test]
#[cfg(target_os = "linux")] // macOS has no /dev/full.
fn output_lost_to_a_full_disk_is_not_a_success() {
    let full = || {
        Stdio::from(
            std::fs::File::options()
                .write(true)
                .open("/dev/full")
                .unwrap(),
        )
    };
    let lost = "markrivet: cannot write to stdout: ";
    let root = project("full-output");
    let request = append(&root);

    // The write landed without its response, so a caller must look first.
    let (code, stderr) = on(&root, "append", &request, full(), "");
    assert_eq!(code, 3, "{stderr}");
    assert!(stderr.starts_with(lost), "{stderr}");
    assert!(holds_note(&root));
    // Neither is a read whose result is missing.
    let (code, stderr) = on(&root, "map", &json!({"path": WIDGETS}), full(), "");
    assert_eq!(code, 3, "{stderr}");
    assert!(stderr.starts_with(lost), "{stderr}");
    // A refusal still says that nothing changed.
    let (code, stderr) = on(&root, "append", &request, full(), "");
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.starts_with(lost), "{stderr}");
    for flag in ["--help", "--version"] {
        let out = run(&[flag], b"", full(), Stdio::piped(), "");
        assert_eq!(out.status.code(), Some(1), "{flag}");
        assert!(out.stderr.starts_with(lost.as_bytes()), "{flag}");
    }
    // Losing stderr as well changes no status.
    let args = ["--root", root.to_str().unwrap(), "map"];
    let map = json!({"path": WIDGETS}).to_string();
    let out = run(&args, map.as_bytes(), full(), closed_pipe(), "");
    assert_eq!(out.status.code(), Some(3));
}
