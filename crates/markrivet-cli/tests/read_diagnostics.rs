mod common;

use common::{project, rivet};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const DOC: &str = "tracking/READ_CASE.md";
const COMPLETE: &str = "# Synthetic\n\n## Action\n\n- [ ] **Needle.**\n";
const MISSING: &str = "# Synthetic\n\n## Other\n\n- [ ] **Needle.**\n";
const AMBIGUOUS: &str =
    "# Synthetic\n\n## Action\n\n- [ ] **Needle.**\n\n# Second\n\n## Action\n\n- [ ] **Other.**\n";

fn setup(source: &str) -> PathBuf {
    let root = project("read-diagnostics");
    std::fs::write(
        root.join(".rivet/project.json"),
        json!({"collections":{"actions":{
            "schema":"tracker-action@1", "files":["tracking/READ_*.md"],
            "section":"Action", "level":2
        }}})
        .to_string(),
    )
    .unwrap();
    std::fs::write(root.join(DOC), source).unwrap();
    root
}

fn read(root: &Path, verb: &str, request: Value) -> Value {
    let before = std::fs::read(root.join(DOC)).unwrap();
    let (code, out) = rivet(root, verb, request);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["status"], "read", "{out}");
    assert_eq!(std::fs::read(root.join(DOC)).unwrap(), before);
    out
}

fn warning(out: &Value, code: &str, path: &str) {
    let notes = out["diagnostics"].as_array().unwrap();
    assert_eq!(notes.len(), 1, "{out}");
    assert_eq!(notes[0]["code"], code, "{out}");
    assert_eq!(notes[0]["path"], path, "{out}");
    assert!(notes[0]["message"].as_str().unwrap().contains("actions"));
}

fn get(root: &Path, section: &str) -> Value {
    read(
        root,
        "get",
        json!({"path":DOC, "select":{
            "kind":"position", "heading_path":["Synthetic",section], "index":0
        }}),
    )
}

#[test]
fn query_reports_a_missing_section_and_keeps_complete_files() {
    let root = setup(MISSING);
    std::fs::write(root.join("tracking/READ_GOOD.md"), COMPLETE).unwrap();
    let out = read(&root, "query", json!({"collection":"actions"}));
    warning(&out, "missing_binding", DOC);
    assert_eq!(out["files"], 2);
    assert_eq!(out["total"], 1);
    assert_eq!(out["items"][0]["path"], "tracking/READ_GOOD.md");
}

#[test]
fn query_reports_a_missing_explicit_path_once_and_keeps_present_files() {
    let root = setup(COMPLETE);
    let missing = "tracking/READ_MISSING.md";
    let out = read(
        &root,
        "query",
        json!({"collection":"actions", "paths":[missing,DOC,missing]}),
    );
    warning(&out, "query_path_missing", missing);
    assert_eq!(out["files"], 1);
    assert_eq!(out["total"], 1);
    assert_eq!(out["items"][0]["path"], DOC);
}

#[test]
fn query_reports_an_ambiguous_section() {
    let root = setup(AMBIGUOUS);
    let out = read(&root, "query", json!({"collection":"actions"}));
    warning(&out, "ambiguous_selector", DOC);
    assert_eq!(out["total"], 0);
}

#[test]
fn get_reports_why_a_missing_section_has_no_typed_guard() {
    let root = setup(MISSING);
    let out = get(&root, "Other");
    warning(&out, "missing_binding", DOC);
    assert!(out.get("typed").is_none());
    assert_eq!(out["content"], "[ ] **Needle.**");
}

#[test]
fn get_reports_why_an_ambiguous_section_has_no_typed_guard() {
    let root = setup(AMBIGUOUS);
    let out = get(&root, "Action");
    warning(&out, "ambiguous_selector", DOC);
    assert!(out.get("typed").is_none());
    assert_eq!(out["content"], "[ ] **Needle.**");
}

#[test]
fn find_reports_why_a_missing_section_has_no_typed_guard() {
    let root = setup(MISSING);
    let out = read(&root, "find", json!({"path":DOC,"text":"Needle"}));
    warning(&out, "missing_binding", DOC);
    assert!(out["matches"][0].get("typed").is_none());
    assert_eq!(out["total"], 1);
}

#[test]
fn find_reports_an_ambiguous_binding_once_per_file() {
    let root = setup(AMBIGUOUS);
    let out = read(&root, "find", json!({"text":"[ ]"}));
    warning(&out, "ambiguous_selector", DOC);
    assert_eq!(out["total"], 2);
    for hit in out["matches"].as_array().unwrap() {
        assert!(hit.get("typed").is_none());
    }
}

#[test]
fn a_failed_binding_keeps_other_typed_guards() {
    let root = setup(COMPLETE);
    let config_path = root.join(".rivet/project.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
    config["collections"]["other"] = config["collections"]["actions"].clone();
    config["collections"]["other"]["section"] = json!("Absent");
    std::fs::write(config_path, config.to_string()).unwrap();
    let got = get(&root, "Action");
    assert_eq!(got["diagnostics"][0]["code"], "missing_binding");
    assert!(
        got["diagnostics"][0]["message"]
            .as_str()
            .unwrap()
            .contains("other")
    );
    assert!(got["typed"]["actions"]["revision"].is_string());
    assert!(got["typed"].get("other").is_none());
    let found = read(&root, "find", json!({"path":DOC,"text":"Needle"}));
    assert_eq!(found["diagnostics"], got["diagnostics"]);
    assert_eq!(
        found["matches"][0]["typed"]["actions"],
        got["typed"]["actions"]["revision"]
    );
}

#[test]
fn complete_reads_keep_their_guards_and_response_shape() {
    let root = setup(COMPLETE);
    let got = get(&root, "Action");
    assert!(got.get("diagnostics").is_none(), "{got}");
    let found = read(&root, "find", json!({"path":DOC,"text":"Needle"}));
    let queried = read(&root, "query", json!({"collection":"actions"}));
    assert_eq!(found["diagnostics"], json!([]));
    assert_eq!(queried["diagnostics"], json!([]));
    assert_eq!(
        got["typed"]["actions"]["revision"],
        found["matches"][0]["typed"]["actions"]
    );
    assert_eq!(
        got["typed"]["actions"]["revision"],
        queried["items"][0]["revision"]
    );
    assert_eq!(
        got["typed"]["actions"]["fields"],
        queried["items"][0]["fields"]
    );
}

#[test]
fn a_nonmember_item_in_a_complete_file_needs_no_warning() {
    let root = setup(&format!("{COMPLETE}\n## Other\n\n- [ ] **Elsewhere.**\n"));
    let got = get(&root, "Other");
    let found = read(&root, "find", json!({"path":DOC,"text":"Elsewhere"}));
    assert!(got.get("typed").is_none());
    assert!(got.get("diagnostics").is_none());
    assert!(found["matches"][0].get("typed").is_none());
    assert_eq!(found["diagnostics"], json!([]));
}
