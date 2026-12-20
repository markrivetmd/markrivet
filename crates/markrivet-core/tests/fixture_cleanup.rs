//! Exercise the real libtest thread teardown, including unwinding and children.
#[path = "../../test-support/mod.rs"]
mod test_support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::process::Stdio;

#[test]
#[ignore = "subprocess probe, invoked by cleanup tests"]
fn cleanup_probe() {
    let control = PathBuf::from(std::env::var_os("FIXTURE_PROBE_CONTROL").unwrap());
    let root = test_support::scratch("cleanup-probe");
    std::fs::write(root.join("payload"), b"debug bytes").unwrap();
    std::fs::write(root.with_extension("sidecar"), b"sidecar bytes").unwrap();
    std::fs::write(control.join("path"), root.as_os_str().as_encoded_bytes()).unwrap();
    if std::env::var_os("FIXTURE_PROBE_FAIL").is_some() {
        panic!("deliberate fixture cleanup failure");
    }
}

fn probe(control: &Path, fail: bool, keep: bool) -> (PathBuf, String) {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "cleanup_probe", "--ignored", "--nocapture"])
        .env("FIXTURE_PROBE_CONTROL", control)
        .env_remove("FIXTURE_PROBE_FAIL")
        .env_remove("MARKRIVET_KEEP_FIXTURES");
    if fail {
        cmd.env("FIXTURE_PROBE_FAIL", "1");
    }
    if keep {
        cmd.env("MARKRIVET_KEEP_FIXTURES", "1");
    }
    let out = cmd.output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.success(), !fail, "{text}");
    let root = PathBuf::from(std::fs::read_to_string(control.join("path")).unwrap());
    (root, text)
}

#[test]
fn passing_and_panicking_tests_remove_roots_and_sidecars() {
    let control = test_support::scratch("cleanup-control");
    std::fs::write(control.join("sentinel"), b"outside edit").unwrap();
    for fail in [false, true] {
        let (root, text) = probe(&control, fail, false);
        assert!(!root.parent().unwrap().exists(), "{text}");
        assert_eq!(
            std::fs::read(control.join("sentinel")).unwrap(),
            b"outside edit"
        );
    }
}

#[test]
fn opt_in_keeps_a_failed_tests_bytes_and_names_its_path() {
    let control = test_support::scratch("cleanup-keep-control");
    let (root, text) = probe(&control, true, true);
    assert_eq!(std::fs::read(root.join("payload")).unwrap(), b"debug bytes");
    assert_eq!(
        std::fs::read(root.with_extension("sidecar")).unwrap(),
        b"sidecar bytes"
    );
    assert!(
        text.contains(&format!(
            "kept fixture {}:",
            root.parent().unwrap().display()
        )),
        "{text}"
    );
    assert!(text.contains("MARKRIVET_KEEP_FIXTURES=1"), "{text}");
    // This probe explicitly opted in; its caller owns disposal after inspection.
    std::fs::remove_dir_all(root.parent().unwrap()).unwrap();
}

#[test]
fn live_children_keep_the_fixture_until_the_caller_reaps_them() {
    use std::io::{BufRead, BufReader};
    // CWD and descriptors are independent ways a child can retain a fixture.
    // A private descriptor table (unshare) and a thread outliving its exited
    // leader exist only on Linux.
    let modes: &[&str] = if cfg!(target_os = "linux") {
        &["cwd", "fd", "private-worker-fd", "exited-leader"]
    } else {
        &["cwd", "fd"]
    };
    // Only the exited-leader script uses it.
    #[cfg(target_os = "linux")]
    let sys_exit = libc::SYS_exit.to_string();
    #[cfg(not(target_os = "linux"))]
    let sys_exit = String::new();
    for &mode in modes {
        let sys_exit = sys_exit.clone();
        let (root, mut child) = std::thread::spawn(move || {
            let root = test_support::scratch("cleanup-live-child");
            std::fs::write(root.join("payload"), b"held bytes").unwrap();
            let script = match mode {
                "fd" => "import os,sys; f=open('payload'); os.chdir('/'); print('ready',flush=True); sys.stdin.read()",
                "private-worker-fd" => r#"
import ctypes, os, sys, threading
def hold():
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.unshare(0x400) != 0: # CLONE_FILES: private descriptor table
        raise OSError(ctypes.get_errno(), 'unshare(CLONE_FILES)')
    with open('payload'):
        os.chdir('/')
        print('ready', flush=True)
        sys.stdin.read()
worker = threading.Thread(target=hold)
worker.start()
worker.join()
"#,
                "exited-leader" => r#"
import ctypes, os, sys, threading
def hold():
    with open('payload'):
        os.chdir('/')
        print('ready', flush=True)
        sys.stdin.read()
threading.Thread(target=hold).start()
ctypes.CDLL(None).syscall(int(sys.argv[1]), 0)
"#,
                _ => "import sys; print('ready',flush=True); sys.stdin.read()",
            };
            let mut child = Command::new("python3")
                .args(["-c", script, &sys_exit])
                .current_dir(&root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn().unwrap();
            let mut ready = String::new();
            BufReader::new(child.stdout.take().unwrap()).read_line(&mut ready).unwrap();
            assert_eq!(ready, "ready\n");
            if mode == "exited-leader" {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                loop {
                    let state = test_support::process::state(child.id());
                    if state == Some('Z') {
                        break;
                    }
                    assert!(std::time::Instant::now() < deadline, "{state:?}");
                    std::thread::yield_now();
                }
            }
            (root, child)
        }).join().unwrap();
        assert!(child.try_wait().unwrap().is_none());
        assert_eq!(std::fs::read(root.join("payload")).unwrap(), b"held bytes");
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
        std::fs::remove_dir_all(root.parent().unwrap()).unwrap();
    }
}
