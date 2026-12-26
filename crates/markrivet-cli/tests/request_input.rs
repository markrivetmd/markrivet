mod common;
use common::*;
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Output, Stdio};

fn run(root: &Path, args: &[&str], input: &[u8]) -> Output {
    let mut child = raw_command()
        .current_dir(root)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    send_request(&mut child, input);
    child.wait_with_output().unwrap()
}

fn same(expected: &Output, actual: &Output) {
    assert_eq!(actual.status.code(), expected.status.code());
    assert_eq!(actual.stdout, expected.stdout);
    assert_eq!(actual.stderr, expected.stderr);
}

fn parity(root: &Path, command: &str, input: &[u8], inline: bool) -> Output {
    let expected = run(root, &[command], input);
    same(&expected, &run(root, &[command, "--request", "-"], input));
    std::fs::write(root.join("request.json"), input).unwrap();
    same(
        &expected,
        &run(root, &[command, "--request", "request.json"], b""),
    );
    if inline {
        let input = std::str::from_utf8(input).unwrap();
        same(
            &expected,
            &run(root, &[command, "--request-json", input], b""),
        );
    }
    expected
}

#[test]
fn sources_share_validation_and_response_bytes() {
    let root = project("request-input-parity");
    for input in [
        br##"{"source":"# Heading\n\nUnicode: \u2603, quotes: ' and backticks: `, $(literal).\n"}"##.as_slice(),
        b"",
        b"not JSON",
        b"[]",
        b"null",
        b"-1",
        br#"{"source":false}"#,
        br#"{"source":"first","source":"second"}"#,
        br#"{"source":"ok","extra":true}"#,
        br#"{"op":"inspect","source":"ok"}"#,
        br#"{"source":"ok"} {}"#,
    ] {
        parity(&root, "inspect", input, true);
    }
    parity(&root, "inspect", b"{\"source\":\"\xff\"}", false);
    parity(&root, "unknown-command", b"{}", true);
    parity(&root, "verify-delete", b"{}", true);
    parity(
        &root,
        "verify-delete",
        br#"{"parent":"a","parent":"b"}"#,
        true,
    );
    parity(&root, "map", br#"{"path":"../outside.md"}"#, true);
    parity(
        &root,
        "map",
        br#"{"path":"tracking/TRACKING_WIDGETS.md"}"#,
        true,
    );

    // Options are accepted on either side of the command. Request filenames
    // resolve from cwd, independently of --root.
    let input = r##"{"source":"# Heading\n"}"##;
    let expected = run(&root, &["inspect", "--pretty"], input.as_bytes());
    std::fs::write(root.join("-request.json"), input).unwrap();
    same(
        &expected,
        &run(
            &root,
            &[
                "--request",
                "./-request.json",
                "--root",
                "/",
                "--pretty",
                "inspect",
            ],
            b"",
        ),
    );
    same(
        &expected,
        &run(
            &root,
            &["--request-json", input, "inspect", "--pretty"],
            b"",
        ),
    );
}

#[test]
fn byte_limits_include_the_verify_delete_exception() {
    let root = project("request-input-limits");
    for (command, limit) in [
        ("inspect", 16 * 1024 * 1024),
        ("verify-delete", 100 * 1024 * 1024),
    ] {
        let mut input = b"{}".to_vec();
        input.resize(limit, b' ');
        let out = parity(&root, command, &input, false);
        assert!(!String::from_utf8_lossy(&out.stdout).contains("request exceeds"));
        input.push(b' ');
        let out = parity(&root, command, &input, false);
        assert_eq!(out.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&out.stdout)
                .contains(&format!("request exceeds {} MiB", limit / 1024 / 1024))
        );
    }
}

#[test]
fn ambiguous_and_unreadable_input_never_reaches_a_write() {
    let root = project("request-input-conflicts");
    let before = std::fs::read(root.join(WIDGETS)).unwrap();
    let request = json!({"path":WIDGETS,"guard":"stale","content":"replacement"}).to_string();
    std::fs::write(root.join("request.json"), &request).unwrap();
    for option in [
        vec!["--request", "request.json"],
        vec!["--request-json", &request],
    ] {
        for stdin in [b"{}".as_slice(), b" ", b"\xff"] {
            let mut args = vec!["set"];
            args.extend_from_slice(&option);
            let out = run(&root, &args, stdin);
            assert_eq!(out.status.code(), Some(1));
            let response: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(response["error"]["code"], "invalid_request");
            assert!(
                response["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("both carry input")
            );
        }
    }
    for args in [
        vec!["set", "--request", "missing.json"],
        vec!["set", "--request", "."],
    ] {
        let out = run(&root, &args, b"");
        assert_eq!(out.status.code(), Some(1));
        let response: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(response["error"]["code"], "invalid_request");
    }
    for args in [
        vec!["init", "--request-json", "{}"],
        vec!["set", "--request"],
        vec!["set", "--request", "--pretty"],
        vec!["set", "--request-json"],
        vec!["set", "--request", "-", "--request", "request.json"],
        vec!["set", "--request-json", "{}", "--request", "request.json"],
        vec!["set", "--request-json", "{}", "--request-json", "{}"],
    ] {
        let out = run(&root, &args, b"");
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains("usage:"));
    }
    assert_eq!(std::fs::read(root.join(WIDGETS)).unwrap(), before);
}

#[test]
fn a_file_and_inline_write_preserve_surrounding_bytes_and_stay_attachment() {
    for file in [true, false] {
        let root = project("request-input-write");
        let source =
            "# Plan\n\nPrefix text.\n\n## Status\n\nOld text.\n\n## Notes\n\nKeep these bytes.\n";
        let path = "plan.md";
        std::fs::write(root.join(path), source).unwrap();
        stamp(&root, path);
        let before = read(&root, path);
        let select = json!({"kind":"heading_path","path":["Plan","Status"]});
        let (_, unit) = rivet(&root, "get", json!({"path":path,"select":select}));
        let id = unit["target"]["id"].clone();
        assert!(id.is_string(), "{unit}");
        let request =
            json!({"path":path,"select":select,"guard":unit["revision"],"part":"body","content":"\nNew text.\n\n"})
                .to_string();
        std::fs::write(root.join("request.json"), &request).unwrap();
        let args = if file {
            vec!["set", "--request", "request.json"]
        } else {
            vec!["set", "--request-json", &request]
        };
        let out = run(&root, &args, b"");
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        let after = read(&root, path);
        // Evidence hashes are refreshed, but all other source bytes survive.
        let strip = |text: &str| {
            let mut out = String::new();
            let mut rest = text;
            while let Some(i) = rest.find("sha256:") {
                out.push_str(&rest[..i + 7]);
                rest = rest[i + 7..].trim_start_matches(|c: char| c.is_ascii_hexdigit());
            }
            out.push_str(rest);
            out
        };
        assert_eq!(
            strip(&after),
            strip(&before.replace("Old text.", "New text."))
        );
        let (_, next) = rivet(&root, "get", json!({"path":path,"select":select}));
        assert_eq!(next["target"]["id"], id);
        assert!(next["text"].as_str().unwrap().contains("New text."));
        let refused = run(&root, &args, b"");
        assert_eq!(refused.status.code(), Some(2));
        assert_eq!(std::fs::read(root.join(path)).unwrap(), after.as_bytes());
    }
}

#[test]
fn the_fixture_lock_wait_goes_to_every_command_that_takes_one() {
    let nowhere = scratch("request-input-lock-wait");
    let cases: Vec<Value> = serde_json::from_str(include_str!(
        "../../markrivet-core/tests/fixtures/request-contract.json"
    ))
    .unwrap();
    let mut takes = std::collections::BTreeSet::new();
    for case in &cases {
        let command = case["command"].as_str().unwrap();
        let mut input = case["input"].clone();
        input["lock_timeout_ms"] = json!("not a number");
        // With no project to open, only the request itself can be refused as
        // invalid, and the reason tells an unknown field from a bad value.
        let out = run(&nowhere, &[command], input.to_string().as_bytes());
        let out: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(out["status"], "invalid", "{command}: {out}");
        let message = out["error"]["message"].as_str().unwrap();
        if message.contains("unknown field `lock_timeout_ms`") {
            assert_eq!(with_fixture_lock_wait(command, &json!({})), json!({}));
        } else {
            assert!(message.contains("expected u64"), "{command}: {message}");
            takes.insert(command);
        }
    }
    assert_eq!(takes, LOCKING_COMMANDS.into_iter().collect());

    for command in LOCKING_COMMANDS {
        let waits = |request: Value| with_fixture_lock_wait(command, &request);
        assert_eq!(
            waits(json!({"path": WIDGETS})),
            json!({"path": WIDGETS, "lock_timeout_ms": FIXTURE_TIMEOUT.as_millis()})
        );
        for named in [json!(1), json!(500), Value::Null] {
            let request = json!({"lock_timeout_ms": named});
            assert_eq!(waits(request.clone()), request);
        }
    }
}
