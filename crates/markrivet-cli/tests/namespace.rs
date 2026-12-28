//! Exercise namespace skip policy in child processes without changing the test runner's environment.
#![cfg(target_os = "linux")]

#[path = "../../test-support/mod.rs"]
mod test_support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

#[test]
fn bind_probe_child() {
    let Some(dir) = std::env::var_os("RIVET_TEST_NAMESPACE_PROBE") else {
        return;
    };
    assert_eq!(
        test_support::namespace::binds(Path::new(&dir)),
        std::env::var_os("RIVET_TEST_NAMESPACE_EXPECT_SUCCESS").is_some()
    );
}

fn probe(dir: &Path, required: bool, success: bool) -> Output {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "bind_probe_child", "--nocapture"])
        .env("RIVET_TEST_NAMESPACE_PROBE", dir)
        .env("PATH", dir)
        .env_remove("RIVET_TEST_REQUIRE_USERNS")
        .env_remove("RIVET_TEST_NAMESPACE_EXPECT_SUCCESS");
    if required {
        command.env("RIVET_TEST_REQUIRE_USERNS", "1");
    }
    if success {
        command.env("RIVET_TEST_NAMESPACE_EXPECT_SUCCESS", "1");
    }
    command.output().unwrap()
}

fn unshare(dir: &Path, script: &str) {
    let path = dir.join("unshare");
    std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn namespace_refusal_skips_locally_and_fails_when_required() {
    let dir = test_support::scratch("namespace-refusal");
    for missing in [false, true] {
        if missing {
            std::fs::remove_file(dir.join("unshare")).unwrap();
        } else {
            unshare(&dir, "echo 'synthetic namespace refusal' >&2; exit 1");
        }
        let skipped = probe(&dir, false, false);
        assert!(skipped.status.success(), "{skipped:?}");
        let stderr = String::from_utf8_lossy(&skipped.stderr);
        assert!(
            stderr.contains("skipped: no bind mount in a user namespace here:"),
            "{stderr}"
        );
        let required = probe(&dir, true, false);
        assert!(!required.status.success(), "{required:?}");
        let stderr = String::from_utf8_lossy(&required.stderr);
        assert!(
            stderr.contains("required by RIVET_TEST_REQUIRE_USERNS:"),
            "{stderr}"
        );
        if !missing {
            assert!(stderr.contains("synthetic namespace refusal"), "{stderr}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn required_namespace_accepts_a_successful_bind_probe() {
    let dir = test_support::scratch("namespace-success");
    unshare(&dir, "exit 0");
    let output = probe(&dir, true, true);
    assert!(output.status.success(), "{output:?}");
    assert!(!String::from_utf8_lossy(&output.stderr).contains("skipped:"));
    std::fs::remove_dir_all(dir).unwrap();
}
