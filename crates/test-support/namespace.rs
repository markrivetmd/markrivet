//! Private user and mount namespaces, for a test that needs a mount of its own.
#![allow(dead_code)] // This module is compiled separately into each test binary.

use std::path::Path;
use std::process::{Command, Stdio};

/// `sh -c script sh args...` as root of a private user and mount namespace.
/// Nothing forks before the script, so what it `exec`s keeps the child's PID.
pub fn command(script: &str, args: &[&Path]) -> Command {
    let mut command = Command::new("unshare");
    command.args(["-rm", "sh", "-c", script, "sh"]).args(args);
    command
}

/// Whether this host lets a namespace bind-mount `dir`. Where it does not, say
/// that the test is skipped, or fail when CI requires namespace coverage.
pub fn binds(dir: &Path) -> bool {
    let probe = command(r#"mount --bind "$1" "$1""#, &[dir])
        .stdin(Stdio::null())
        .output();
    let why = match probe {
        Ok(out) if out.status.success() => return true,
        Ok(out) => String::from_utf8_lossy(&out.stderr).trim().to_string(),
        Err(error) => error.to_string(),
    };
    refused("bind mount in a user namespace", &why);
    false
}

/// Fail required namespace coverage, or report why the local test is skipped.
pub fn refused(what: &str, why: &str) {
    if std::env::var_os("RIVET_TEST_REQUIRE_USERNS").is_some() {
        panic!("{what} required by RIVET_TEST_REQUIRE_USERNS: {why}");
    }
    eprintln!("skipped: no {what} here: {why}");
}
