//! `stamp-list` through the process: what it reports, and that a refusal leaves the
//! file byte-identical.
mod common;
use common::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const PATH: &str = "tracking/TRACKING_STAYS.md";
const OWN: &str = "<!-- stay:itemID01 subhash=sha256:000000000000 -->";

fn fixture(name: &str, source: &str) -> PathBuf {
    let root = project(name);
    std::fs::write(root.join(PATH), source).unwrap();
    root
}

fn refused(root: &Path, command: &str, request: Value, code: &str) -> String {
    let before = std::fs::read(root.join(PATH)).unwrap();
    let (exit, out) = rivet(root, command, request);
    assert_eq!(exit, 2, "{out}");
    assert_eq!(out["error"]["code"], code, "{out}");
    assert_eq!(std::fs::read(root.join(PATH)).unwrap(), before, "{out}");
    out["error"]["message"].as_str().unwrap().to_string()
}

fn action(rest: &str) -> String {
    format!("# Stays\n\n## Action\n\n- [ ] `agent` **One.** {rest}\n")
}

#[test]
fn stamp_list_adds_the_container_a_stamped_list_lacks_and_then_refuses() {
    let src = action(&format!("Text. {OWN}")) + "\nAfter.\n";
    let root = fixture("stays-list", &src);
    let action = json!({"path": PATH, "items": true});
    let (code, map) = rivet(&root, "map", action);
    assert_eq!(code, 0, "{map}");
    let list = |map: &Value| {
        let outline = map["outline"].as_array().unwrap();
        outline
            .iter()
            .find(|e| e["kind"] == "list")
            .unwrap()
            .clone()
    };
    // `map` gives a list a guard whether or not a stay names it.
    assert_eq!(list(&map)["id"], Value::Null, "{map}");
    let mut request = json!({"path": PATH, "guard": list(&map)["revision"],
        "select": {"kind": "position", "heading_path": ["Action"], "index": 0}});
    request["preview"] = json!(true);
    let (code, out) = rivet(&root, "stamp-list", request.clone());
    assert_eq!(code, 0, "{out}");
    assert_eq!(read(&root, PATH), src, "a preview writes nothing");
    request["preview"] = json!(false);
    let (code, out) = rivet(&root, "stamp-list", request.clone());
    assert_eq!(code, 0, "{out}");
    let id = out["ops"][0]["id"].as_str().unwrap();
    assert_eq!(
        out["ops"][0]["minted"],
        json!([{"id": id, "kind": "list", "line": 5}])
    );
    let after = read(&root, PATH);
    let line = after.lines().nth(5).unwrap();
    assert!(
        line.starts_with(&format!("<!-- stay:{id} hash=sha256:")),
        "{line}"
    );
    assert_eq!(after.replacen(&format!("{line}\n"), "", 1), src);
    let (_, map) = rivet(&root, "map", json!({"path": PATH}));
    assert_eq!(list(&map)["id"], id);
    assert_eq!(list(&map)["revision"], out["ops"][0]["revision"]);
    // The old guard is stale, and the new one names a list that has its stay.
    refused(&root, "stamp-list", request.clone(), "guard_conflict");
    request["guard"] = list(&map)["revision"].clone();
    refused(&root, "stamp-list", request.clone(), "already_exists");
    request["select"] = json!({"kind": "heading_path", "path": ["Action"]});
    refused(&root, "stamp-list", request, "invalid_request");
}
