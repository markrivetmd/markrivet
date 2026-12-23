//! `drop-stay` through the process: what it reports, what a project's bindings
//! add to its verification, and that a refusal leaves the file byte-identical.
mod common;
use common::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const PATH: &str = "tracking/TRACKING_STAYS.md";
const OWN: &str = "<!-- stay:itemID01 subhash=sha256:000000000000 -->";
const HAND: &str = "<!-- stay:handID01 -->";

fn fixture(name: &str, source: &str) -> PathBuf {
    let root = project(name);
    std::fs::write(root.join(PATH), source).unwrap();
    root
}

fn guard(root: &Path) -> Value {
    let (code, out) = rivet(root, "map", json!({"path": PATH}));
    assert_eq!(code, 0, "{out}");
    out["revision"].clone()
}

fn request(root: &Path, id: &str) -> Value {
    json!({"path": PATH, "id": id, "guard": guard(root)})
}

/// The typed fields of the item `itemID01` in the `actions` collection.
fn fields(root: &Path) -> Value {
    let select = json!({"kind": "id", "id": "itemID01"});
    let (code, out) = rivet(root, "get", json!({"path": PATH, "select": select}));
    assert_eq!(code, 0, "{out}");
    out["typed"]["actions"]["fields"].clone()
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
fn a_dropped_duplicate_names_the_stay_that_remains_and_every_citation_left() {
    let src = action(&format!(
        "Context.\n      **Gate**: it passes. {HAND} {OWN}"
    ));
    let root = fixture("stays-drop", &src);
    let cites = "tracking/TRACKING_CITES.md";
    std::fs::write(
        root.join(cites),
        "# Cites\n\n## Action\n\n- [ ] **Two.** After item:handID01.\n",
    )
    .unwrap();
    assert_eq!(fields(&root)["gate"], format!("it passes. {HAND}"));
    let mut preview = request(&root, "handID01");
    preview["preview"] = json!(true);
    let (code, shown) = rivet(&root, "drop-stay", preview);
    assert_eq!(code, 0, "{shown}");
    assert_eq!(shown["status"], "preview");
    assert_eq!(read(&root, PATH), src, "a preview writes nothing");
    let (code, out) = rivet(&root, "drop-stay", request(&root, "handID01"));
    assert_eq!(code, 0, "{out}");
    assert_eq!(out["status"], "applied");
    for out in [&shown, &out] {
        assert_eq!(out["ops"][0]["dropped"], json!(["handID01"]));
        assert_eq!(out["ops"][0]["id"], "itemID01");
        assert_eq!(
            out["dangling_citations"],
            json!([{"id": "handID01", "path": cites, "line": 5}])
        );
    }
    let after = read(&root, PATH);
    assert_eq!(after, src.replace(&format!(" {HAND}"), ""));
    let mut want = fields(&root);
    assert_eq!(want["gate"], "it passes.");
    want["gate"] = json!(format!("it passes. {HAND}"));
    std::fs::write(root.join(PATH), &src).unwrap();
    assert_eq!(fields(&root), want, "every other field reads the same");
}

#[test]
fn dropped_debris_names_no_unit() {
    let src = format!("<!-- stay:loneID01 -->\n\n{}", action(OWN));
    let root = fixture("stays-debris", &src);
    let (code, out) = rivet(&root, "drop-stay", request(&root, "loneID01"));
    assert_eq!(code, 0, "{out}");
    assert_eq!(out["ops"], json!([{"dropped": ["loneID01"]}]));
    assert_eq!(read(&root, PATH), format!("\n{}", action(OWN)));
}

#[test]
fn a_drop_that_changes_a_typed_field_or_collection_is_refused() {
    // Without the marker the bold text follows the tag, and reads as the title.
    let title =
        format!("# Stays\n\n## Action\n\n- [ ] `agent` {HAND}\n      **One.** Text. {OWN}\n");
    let root = fixture("stays-field", &title);
    assert_eq!(fields(&root)["title"], Value::Null);
    let message = refused(
        &root,
        "drop-stay",
        request(&root, "handID01"),
        "invalid_content",
    );
    assert!(message.contains("a typed field"), "{message}");
    // Without the marker the heading is the one a collection binds.
    let heading =
        format!("# Stays\n\n## Action {HAND}\n<!-- stay:headID01 -->\n\n- [ ] **One.** {OWN}\n");
    let root = fixture("stays-binding", &heading);
    let message = refused(
        &root,
        "drop-stay",
        request(&root, "handID01"),
        "invalid_content",
    );
    assert!(message.contains("a collection's section"), "{message}");
}

#[test]
fn a_refused_drop_leaves_the_file_byte_identical() {
    let src = action(&format!("Text. {HAND} {OWN}")).replace('\n', "\r\n");
    let root = fixture("stays-refused", &src);
    refused(
        &root,
        "drop-stay",
        request(&root, "absentID"),
        "missing_selector",
    );
    refused(
        &root,
        "drop-stay",
        request(&root, "itemID01"),
        "invalid_request",
    );
    let mut stale = request(&root, "handID01");
    stale["guard"] = json!("rivet:v1:document:00000000000000000000000000000000");
    refused(&root, "drop-stay", stale, "guard_conflict");
    let drop = json!({"op": "drop_stay", "id": "handID01", "guard": guard(&root)});
    let stamp = json!({"op": "stamp", "guard": guard(&root)});
    for ops in [json!([drop, stamp]), json!([drop, drop])] {
        let message = refused(
            &root,
            "write",
            json!({"path": PATH, "ops": ops}),
            "invalid_request",
        );
        assert!(message.contains("the only op"), "{message}");
    }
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
