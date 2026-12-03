mod common;

use common::{WIDGETS, project, read, rivet, spawn};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn get_request() -> Value {
    json!({"path":WIDGETS,"select":{"kind":"position","heading_path":["Action"],"index":1}})
}

fn setup() -> PathBuf {
    let root = project("lean-reads");
    std::fs::write(
        root.join(".rivet/project.json"),
        json!({"collections":{"actions":{
            "schema":"tracker-action@1","files":["tracking/READ_*.md"],
            "section":"Action","level":2,"subsections":true
        }}})
        .to_string(),
    )
    .unwrap();
    for (path, source) in [
        (
            "tracking/READ_A.md",
            "# Synthetic\n\n## Action\n\n- [ ] **First.**\n      **Gate**: none <!-- stay:aaaaaaa1 subhash=sha256:000000000000 -->\n\n- [ ] **Unstamped.**\n\n### Phase\n\n- [ ] **Second.** <!-- stay:aaaaaaa2 subhash=sha256:000000000000 -->\n",
        ),
        (
            "tracking/READ_B.md",
            "# Synthetic\n\n## Action\n\n- [ ] **Third.** <!-- stay:bbbbbbb1 subhash=sha256:000000000000 -->\n",
        ),
        ("tracking/READ_C.md", "# Missing binding\n"),
    ] {
        std::fs::write(root.join(path), source).unwrap();
    }
    root
}

fn success(root: &Path, command: &str, request: Value) -> Value {
    let (code, out) = rivet(root, command, request);
    assert_eq!(code, 0, "{out}");
    out
}

#[test]
fn default_reads_keep_their_serialized_bytes() {
    let root = project("default-read-bytes");
    let cases: Value =
        serde_json::from_str(include_str!("fixtures/read_outputs_c3a6162.json")).unwrap();
    for case in cases.as_array().unwrap() {
        let command = case["command"].as_str().unwrap();
        let output = spawn(&root, command, &case["request"], &[])
            .wait_with_output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, case["stdout"].as_str().unwrap().as_bytes());
        let mut request = case["request"].clone();
        request[if command == "get" {
            "representation"
        } else {
            "compact"
        }] = Value::Null;
        let output = spawn(&root, command, &request, &[])
            .wait_with_output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, case["stdout"].as_str().unwrap().as_bytes());
    }
}

#[test]
fn get_selects_one_payload_and_keeps_its_guards() {
    let root = project("get-representation");
    let before = read(&root, WIDGETS);
    let full = success(&root, "get", get_request());
    for representation in ["text", "content", "typed"] {
        let mut request = get_request();
        request["representation"] = json!(representation);
        request["path"] = json!("./tracking//./TRACKING_WIDGETS.md");
        let got = success(&root, "get", request);
        assert_eq!(got[representation], full[representation]);
        assert_eq!(got["path"], full["path"]);
        assert_eq!(got["target"], full["target"]);
        assert_eq!(got["revision"], full["revision"]);
        assert!(got.get("checked").is_none());
        for other in ["text", "content", "typed"] {
            assert_eq!(got.get(other).is_some(), other == representation);
        }
    }
    for select in [
        json!({"kind":"document"}),
        json!({"kind":"heading_path","path":["Action"]}),
        json!({"kind":"frontmatter_key","key":"status"}),
    ] {
        let full = success(&root, "get", json!({"path":WIDGETS,"select":select}));
        let got = success(
            &root,
            "get",
            json!({"path":WIDGETS,"select":select,"representation":"text"}),
        );
        assert_eq!(got["text"], full["text"]);
        assert!(got.get("body").is_none());
        assert!(got.get("value").is_none());
    }
    assert_eq!(read(&root, WIDGETS), before);
}

#[test]
fn unavailable_representations_and_invalid_options_are_refused() {
    let root = project("get-unavailable-representation");
    let before = read(&root, WIDGETS);
    for representation in ["content", "typed"] {
        let (code, out) = rivet(
            &root,
            "get",
            json!({"path":WIDGETS,"select":{"kind":"document"},"representation":representation}),
        );
        assert_eq!(code, 2, "{out}");
        assert_eq!(out["error"]["code"], "invalid_request");
    }
    let mut request = get_request();
    request["representation"] = json!("markdown");
    assert_eq!(rivet(&root, "get", request).0, 1);
    assert_eq!(
        rivet(
            &root,
            "query",
            json!({"collection":"actions","compact":"yes"})
        )
        .0,
        1
    );
    let mut request = get_request();
    request["representation"] = json!("typed");
    request["max_bytes"] = json!(1);
    assert_eq!(
        rivet(&root, "get", request).1["error"]["code"],
        "limit_exceeded"
    );
    std::fs::write(root.join("unbound.md"), "- [ ] **Unbound.**\n").unwrap();
    let mut request =
        json!({"path":"unbound.md","select":{"kind":"position","heading_path":null,"index":0}});
    let plain = success(&root, "get", request.clone());
    assert!(plain.get("typed").is_none());
    request["representation"] = json!("typed");
    let (code, out) = rivet(&root, "get", request);
    assert_eq!(code, 2, "{out}");
    assert!(
        out["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no typed representation")
    );
    assert_eq!(out["error"]["code"], "invalid_request");
    assert_eq!(read(&root, WIDGETS), before);
}

#[test]
fn compact_query_groups_paths_and_preserves_paging_and_warnings() {
    let root = setup();
    let request = json!({"collection":"actions","fields":["title"],"limit":3});
    let full = success(&root, "query", request.clone());
    let mut request = request;
    request["compact"] = json!(true);
    let got = success(&root, "query", request.clone());
    assert!(got.get("items").is_none());
    assert_eq!(got["groups"].as_array().unwrap().len(), 1);
    assert_eq!(got["groups"][0]["path"], "tracking/READ_A.md");
    assert_eq!(
        got["columns"],
        json!(["id", "revision", "fields", "details"])
    );
    let items = got["groups"][0]["rows"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(
        items[0],
        json!(["aaaaaaa1",full["items"][0]["revision"],{"title":"First."},{"subsection":[]}])
    );
    assert_eq!(items[1][0], Value::Null);
    assert_eq!(items[1][3]["addressing"], "position");
    assert_eq!(items[1][3]["select"], full["items"][1]["select"]);
    assert_eq!(items[2][3]["subsection"], json!(["Phase"]));
    for key in ["diagnostics", "next_cursor", "total", "files", "truncated"] {
        assert_eq!(got[key], full[key]);
    }
    assert_eq!(got["diagnostics"][0]["code"], "missing_binding");
    request["cursor"] = got["next_cursor"].clone();
    let next = success(&root, "query", request.clone());
    assert_eq!(next["groups"][0]["path"], "tracking/READ_B.md");
    assert_eq!(next["groups"][0]["rows"][0][0], "bbbbbbb1");
    assert_eq!(next["next_cursor"], Value::Null);
    std::fs::write(root.join("tracking/READ_B.md"), "# Changed\n").unwrap();
    assert_eq!(
        rivet(&root, "query", request).1["error"]["code"],
        "stale_cursor"
    );
}

#[test]
fn compact_query_keeps_readiness_empty_pages_and_file_records() {
    let root = setup();
    let request = json!({"collection":"actions","ready":{"field":"gate"}});
    let full = success(&root, "query", request.clone());
    let mut request = request;
    request["compact"] = json!(true);
    let got = success(&root, "query", request);
    assert_eq!(got["readiness"], full["readiness"]);
    assert_eq!(
        got["groups"][0]["rows"][0][3]["wait"],
        full["items"][0]["wait"]
    );
    let empty = success(
        &root,
        "query",
        json!({"collection":"actions","compact":true,"where":[{"field":"done","op":"eq","value":true}]}),
    );
    assert_eq!(empty["groups"], json!([]));
    assert_eq!(empty["total"], 0);
    std::fs::write(root.join(".rivet/schemas/record.json"), json!({"id":"record","version":1,"item":"file","fields":{"status":{"type":"string","from":"key","key":"status"}}}).to_string()).unwrap();
    std::fs::write(
        root.join(".rivet/project.json"),
        json!({"collections":{"records":{"schema":"record@1","files":["tracking/READ_*.md"]}}})
            .to_string(),
    )
    .unwrap();
    for path in [
        "tracking/READ_A.md",
        "tracking/READ_B.md",
        "tracking/READ_C.md",
    ] {
        std::fs::write(root.join(path), "---\nstatus: draft\n---\n# Synthetic\n").unwrap();
    }
    let full = success(&root, "query", json!({"collection":"records","fields":[]}));
    let got = success(
        &root,
        "query",
        json!({"collection":"records","compact":true,"fields":[]}),
    );
    assert_eq!(got["item"], "file");
    assert_eq!(got["groups"].as_array().unwrap().len(), 3);
    assert_eq!(
        got["groups"][0]["rows"][0],
        json!([full["items"][0]["revision"], {}])
    );
}

#[test]
fn selected_get_keeps_binding_diagnostics_and_available_typed_guards() {
    let root = setup();
    let path = "tracking/READ_A.md";
    let mut config: Value = serde_json::from_str(&read(&root, ".rivet/project.json")).unwrap();
    config["collections"]["missing"] = json!({
        "schema":"tracker-action@1", "files":["tracking/READ_*.md"], "section":"Missing", "level":2
    });
    std::fs::write(root.join(".rivet/project.json"), config.to_string()).unwrap();
    let request = json!({"path":path,"select":{"kind":"id","id":"aaaaaaa1"}});
    let full = success(&root, "get", request.clone());
    assert_eq!(full["diagnostics"][0]["code"], "missing_binding");
    for representation in ["text", "content", "typed"] {
        let mut request = request.clone();
        request["representation"] = json!(representation);
        let got = success(&root, "get", request);
        assert_eq!(got[representation], full[representation]);
        assert_eq!(got["diagnostics"], full["diagnostics"]);
    }
}

#[test]
fn compact_reads_save_at_least_forty_percent_on_twenty_items() {
    let root = project("compact-read-size");
    let mut source = String::from("# Synthetic\n\n## Action\n\n");
    for i in 1..=20 {
        source.push_str(&format!(
            "- [ ] `agent` **Refresh fixture set {i} before the release. (2026-11-28)** Context: one paragraph of reasoning about why set {i} matters and what was tried.\n      **Gate**: the fixture diff for set {i} is empty. <!-- stay:a{i:07} subhash=sha256:000000000000 -->\n\n"
        ));
    }
    std::fs::write(root.join(WIDGETS), &source).unwrap();
    let query = json!({"collection":"actions","paths":[WIDGETS],"fields":["title","gate"],
        "where":[{"field":"done","op":"eq","value":false}]});
    let full = success(&root, "query", query.clone());
    assert_eq!(full["total"], 20);
    let mut query = query;
    query["compact"] = json!(true);
    let compact = success(&root, "query", query);
    assert_eq!(compact["columns"], json!(["id", "revision", "fields"]));
    assert_eq!(compact["groups"][0]["rows"].as_array().unwrap().len(), 20);
    assert!(compact.to_string().len() * 100 <= full.to_string().len() * 60);
    let get = json!({"path":WIDGETS,"select":{"kind":"id","id":"a0000001"}});
    let full = success(&root, "get", get.clone());
    for representation in ["text", "content", "typed"] {
        let mut get = get.clone();
        get["representation"] = json!(representation);
        let selected = success(&root, "get", get);
        assert!(
            selected.to_string().len() * 100 <= full.to_string().len() * 60,
            "{representation}: {} versus {}",
            selected.to_string().len(),
            full.to_string().len()
        );
    }
    assert_eq!(read(&root, WIDGETS), source);
}
