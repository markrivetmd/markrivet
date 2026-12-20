//! One file under two names: a case- or normalization-insensitive directory,
//! as a default macOS volume is, and a bind mount. Each is made in a private
//! mount namespace, and a host that refuses one skips its test and says so.
#![cfg(target_os = "linux")]
mod common;
#[path = "common/move_fixture.rs"]
mod fixture;
use common::*;
use fixture::*;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn empty_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("spelling-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// `sh -c script sh args...` as root of a private user and mount namespace.
fn in_namespace(script: &str, args: &[&Path]) -> Output {
    let mut command = Command::new("unshare");
    without_debug_hooks(&mut command)
        .args(["-rm", "sh", "-c", script, "sh"])
        .args(args)
        .env("MR", env!("CARGO_BIN_EXE_markrivet"))
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

const CASEFOLD: &str =
    r#"mount -t tmpfs -o casefold tmpfs "$1" && mkdir "$1/p" && chattr +F "$1/p""#;

#[test]
fn a_path_spelled_otherwise_than_on_disk_is_refused() {
    let mount = empty_dir("casefold");
    let probe = in_namespace(CASEFOLD, &[&mount]);
    if !probe.status.success() {
        eprintln!(
            "skipped: no case-insensitive tmpfs in a user namespace here: {}",
            String::from_utf8_lossy(&probe.stderr)
        );
        return;
    }
    // Stored names: Notes/Tracking.md, and Café.md with a combining accent (NFD).
    let script = format!(
        r##"set -e
{CASEFOLD}
cd "$1/p"
"$MR" init >/dev/null
mkdir Notes
printf '# Plan\n' > Notes/Tracking.md
printf '# Cafe\n' > "$(printf 'Cafe\314\201.md')"
for path in Notes/Tracking.md notes/Tracking.md Notes/tracking.md NOTES/TRACKING.md \
    'Caf\u00e9.md' 'Cafe\u0301.md' 'cafe\u0301.md'; do
  "$MR" map --request-json "{{\"path\": \"$path\"}}" || true
  echo
done
"$MR" create --request-json '{{"path": "Notes/TRACKING.md", "content": "# New\n"}}' || true
echo
cat Notes/Tracking.md
"##
    );
    let out = in_namespace(&script, &[&mount]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{text}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let replies: Vec<Value> = text
        .lines()
        .filter(|l| l.starts_with('{'))
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let codes: Vec<&str> = replies
        .iter()
        .map(|r| {
            if r["ok"] == true {
                "ok"
            } else {
                r["error"]["code"].as_str().unwrap()
            }
        })
        .collect();
    assert_eq!(
        codes,
        [
            "ok",
            "path_rejected",
            "path_rejected",
            "path_rejected",
            "path_rejected",
            "ok",
            "path_rejected",
            // A new name that would land on the stored one.
            "path_rejected",
        ],
        "{text}"
    );
    assert!(
        replies[1]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("stored under another spelling"),
        "{text}"
    );
    assert!(text.ends_with("# Plan\n"), "{text}");
}

#[test]
fn a_move_between_two_names_of_one_file_is_refused() {
    let s = MoveStore::new("tight", false);
    let request = s.request();
    let before_a = s.read(A);
    let before_status = s.git(&["status", "--porcelain"]);
    let script = r#"mount --bind "$1/tracking/A.md" "$1/tracking/B.md" && cd "$1" &&
        HOME="$2" XDG_CONFIG_HOME="$2" "$MR" --root "$1" move --request-json "$3"; echo "exit=$?""#;
    let probe = in_namespace(r#"mount --bind "$1" "$1" && echo ok"#, &[&s.root]);
    if !probe.status.success() {
        eprintln!("skipped: no bind mount in a user namespace here");
        return;
    }
    let request = Path::new(&request.to_string()).to_path_buf();
    let out = in_namespace(script, &[&s.root, &s.home, &request]);
    let text = String::from_utf8_lossy(&out.stdout);
    let reply: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert!(text.contains("exit=2"), "{text}");
    assert_eq!(reply["error"]["code"], "invalid_request", "{text}");
    assert_eq!(
        reply["error"]["message"], "move paths name one file",
        "{text}"
    );
    // Outside the namespace the two files are as they were.
    assert_eq!(s.read(A), before_a);
    assert_eq!(s.git(&["status", "--porcelain"]), before_status);
}
