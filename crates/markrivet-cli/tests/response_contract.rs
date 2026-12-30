//! Pin command response keys without freezing revisions, ids, paths or timings.
mod common;
#[path = "common/move_fixture.rs"]
mod move_fixture;
use common::*;
use markrivet_core::{Document, document::Target};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

const SOURCE: &str = "---\nstatus: active\ngenerated: {at: old, by: agent/example}\nverified: [{by: agent/example, at: old}]\n---\n\n# Synthetic\n\n## Action\n\n- [ ] `agent` **First**\n- [x] `agent` **Second**\n\n## Notes\n\nPlain sentence to replace.\n\nParagraph to remove.\n";

struct Store {
    root: PathBuf,
}
impl Store {
    fn new() -> Self {
        let root = project("response-contract");
        for entry in std::fs::read_dir(root.join("tracking")).unwrap() {
            std::fs::remove_file(entry.unwrap().path()).unwrap();
        }
        std::fs::write(root.join(WIDGETS), SOURCE).unwrap();
        stamp(&root, WIDGETS);
        std::fs::create_dir_all(root.join("archive/month")).unwrap();
        std::fs::write(
            root.join("archive/month/closed.md"),
            "# Archive\n\n## Closed\n",
        )
        .unwrap();
        stamp(&root, "archive/month/closed.md");
        let s = Self { root };
        let mut config = s.config();
        config["collections"]["actions"]["archive"] = json!(["archive/**/*.md"]);
        config["prune"] = json!({"files":["tracking/*.md"]});
        s.put_config(config);
        std::fs::create_dir_all(s.root.join(".rivet/views")).unwrap();
        std::fs::write(
            s.root.join(".rivet/views/report.json"),
            json!({"version":1,"query":Self::query()}).to_string(),
        )
        .unwrap();
        s.git(&["init", "-q", "-b", "main"]);
        s.git(&["config", "user.name", "Synthetic Tester"]);
        s.git(&["config", "user.email", "tester@example.invalid"]);
        s.commit();
        s
    }
    fn query() -> Value {
        json!({"collection":"actions","measures":{"n":{"op":"count"}}})
    }
    fn config(&self) -> Value {
        serde_json::from_str(&read(&self.root, ".rivet/project.json")).unwrap()
    }
    fn put_config(&self, config: Value) {
        std::fs::write(self.root.join(".rivet/project.json"), config.to_string()).unwrap();
    }
    fn commit_mode(&self) {
        let mut config = self.config();
        config["git"] = json!({"commit":"per-write","on_dirty":"refuse"});
        self.put_config(config);
        self.commit();
    }
    fn git(&self, args: &[&str]) -> String {
        let home = self.root.with_extension("git-home");
        std::fs::create_dir_all(&home).unwrap();
        let out = git_command(&self.root, &home, args).output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().into()
    }
    fn commit(&self) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "--allow-empty", "-qm", "synthetic fixture"]);
    }
    fn ok(&self, command: &str, request: Value) -> Value {
        let (code, body) = rivet(&self.root, command, request);
        assert_eq!(code, 0, "{command}: {body}");
        body
    }
    fn selected(&self, select: Value) -> Value {
        self.ok("get", json!({"path":WIDGETS,"select":select}))
    }
    fn doc_guard(&self) -> Value {
        self.ok("map", json!({"path":WIDGETS}))["revision"].clone()
    }
    fn id(&self) -> String {
        let doc = Document::parse(&read(&self.root, WIDGETS)).unwrap();
        doc.target_ids(Target::Item { list: 0, item: 0 })[0].clone()
    }
    fn write_request(&self, command: &str) -> Value {
        let id = self.id();
        let item = self.selected(json!({"kind":"id","id":id}));
        let notes = json!({"kind":"heading_path","path":["Synthetic","Notes"]});
        let section = self.selected(notes.clone());
        let key = self.selected(json!({"kind":"frontmatter_key","key":"generated"}));
        let mut request = match command {
            "write" => {
                json!({"ops":[{"op":"set","select":{"kind":"frontmatter_key","key":"status"},"guard":self.selected(json!({"kind":"frontmatter_key","key":"status"}))["revision"],"content":"parked"}]})
            }
            "set" => {
                json!({"select":{"kind":"id","id":id},"guard":item["revision"],"content":"[x] `agent` **First changed**"})
            }
            "insert" => {
                json!({"select":notes,"position":"end","guard":section["revision"],"content":"### Child\n\nNew text."})
            }
            "delete" => json!({"select":{"kind":"id","id":id},"guard":item["revision"]}),
            "stamp" => {
                std::fs::write(
                    self.root.join(WIDGETS),
                    read(&self.root, WIDGETS) + "\n## New section\n",
                )
                .unwrap();
                json!({"guard":self.doc_guard()})
            }
            "update-item" => {
                json!({"collection":"actions","id":id,"guard":item["typed"]["actions"]["revision"],"set":{"done":true}})
            }
            "insert-item" => {
                json!({"collection":"actions","position":"end","guard":self.ok("map",json!({"path":WIDGETS}))["collections"][0]["revision"],"fields":{"title":"Third","actor":"agent"}})
            }
            "append" => {
                json!({"select":notes,"guard":section["revision"],"content":"Added paragraph."})
            }
            "add-key" => json!({"key":"extra","value":"synthetic","guard":self.doc_guard()}),
            "set-key-field" => {
                json!({"key_path":["generated","at"],"value":"new","guard":key["revision"]})
            }
            "set-key-fields" => {
                json!({"key":"generated","fields":[{"field":"at","value":"new"},{"field":"by","value":"agent/other"}],"guard":key["revision"]})
            }
            "delete-key" => {
                json!({"key":"status","guard":self.selected(json!({"kind":"frontmatter_key","key":"status"}))["revision"]})
            }
            "append-key-item" => {
                json!({"key":"verified","item":{"by":"agent/other","at":"new"},"guard":self.selected(json!({"kind":"frontmatter_key","key":"verified"}))["revision"]})
            }
            "replace-in-section" => {
                json!({"select":notes,"guard":section["revision"],"old":"Plain sentence","new":"Replacement sentence"})
            }
            "remove-paragraph-in-section" => {
                json!({"select":notes,"guard":section["revision"],"old":"Paragraph to remove."})
            }
            "rejoin" => {
                let text = read(&self.root, WIDGETS)
                    .replace("**First**", "**First** Wrapped `code\n  span` here.");
                std::fs::write(self.root.join(WIDGETS), &text).unwrap();
                let line = text
                    .lines()
                    .position(|s| s.contains("Wrapped `code"))
                    .unwrap()
                    + 1;
                let select = json!({"kind":"heading_path","path":["Synthetic","Action"]});
                json!({"select":select,"guard":self.selected(select.clone())["revision"],"line":line})
            }
            "adopt-stay" => {
                std::fs::write(
                    self.root.join(WIDGETS),
                    "## Action\n\n- [ ] First <!-- stay:custom01 -->\n- [ ] Second\n",
                )
                .unwrap();
                let doc = Document::parse(&read(&self.root, WIDGETS)).unwrap();
                json!({"id":"custom01","guard":doc.target_revision(Target::Block(doc.lists[0].block))})
            }
            "drop-stay" => {
                let text = read(&self.root, WIDGETS);
                std::fs::write(
                    self.root.join(WIDGETS),
                    text.replacen("**First**", "**First** Text <!-- stay:custom01 -->", 1),
                )
                .unwrap();
                json!({"id":"custom01","guard":self.doc_guard()})
            }
            "stamp-list" => {
                let doc = Document::parse(&read(&self.root, WIDGETS)).unwrap();
                let list = doc.stay_ids(&doc.blocks[doc.lists[0].block].markers)[0].clone();
                let marker = format!("<!-- stay:{list} ");
                let kept: Vec<&str> = doc
                    .source
                    .lines()
                    .filter(|l| !l.starts_with(&marker))
                    .collect();
                std::fs::write(self.root.join(WIDGETS), kept.join("\n") + "\n").unwrap();
                let doc = Document::parse(&read(&self.root, WIDGETS)).unwrap();
                json!({"select":{"kind":"id","id":id},"guard":doc.target_revision(Target::Block(doc.lists[0].block))})
            }
            "refresh" => {
                let text = read(&self.root, WIDGETS);
                let expect = text
                    .split("subhash=")
                    .nth(1)
                    .unwrap()
                    .split_whitespace()
                    .next()
                    .unwrap()
                    .strip_prefix("sha256:")
                    .unwrap();
                std::fs::write(
                    self.root.join(WIDGETS),
                    text.replace("**First**", "**Changed**"),
                )
                .unwrap();
                json!({"select":[{"id":id,"expect":expect}],"guard":self.doc_guard()})
            }
            _ => panic!("missing write scenario: {command}"),
        };
        request["path"] = json!(WIDGETS);
        request
    }
}

// Exact root keys, plus the keys of transport-level error/commit/op objects.
// Values and dynamic maps such as analytics groups are deliberately not goldened.
fn shape(exit: i32, body: &Value) -> Value {
    fn keys(v: &Value) -> Value {
        json!(
            v.as_object()
                .expect("response object")
                .keys()
                .collect::<BTreeSet<_>>()
        )
    }
    let mut out = json!({"exit":exit,"keys":keys(body)});
    for name in ["error", "commit"] {
        if body[name].is_object() {
            out[name] = keys(&body[name]);
        }
    }
    if let Some(ops) = body["ops"].as_array() {
        out["ops"] = json!(ops.iter().map(keys).collect::<Vec<_>>());
    }
    if let Some(code) = body.pointer("/error/code") {
        out["code"] = code.clone();
    }
    out
}

fn record(
    out: &mut BTreeMap<String, Value>,
    command: &str,
    case: &str,
    response: (i32, Value),
    exit: i32,
) {
    assert_eq!(response.0, exit, "{command}/{case}: {}", response.1);
    assert_eq!(
        response.1["ok"],
        exit == 0,
        "{command}/{case}: {}",
        response.1
    );
    let cases = out
        .entry(command.into())
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .unwrap();
    assert!(
        cases
            .insert(case.into(), shape(response.0, &response.1))
            .is_none(),
        "duplicate {command}/{case}"
    );
}

#[test]
fn public_command_response_key_sets() {
    let requests: Vec<Value> = serde_json::from_str(include_str!(
        "../../markrivet-core/tests/fixtures/request-contract.json"
    ))
    .unwrap();
    let mut observed = BTreeMap::new();
    for case in &requests {
        let command = case["command"].as_str().unwrap();
        if matches!(
            command,
            "move" | "archive-copy" | "verify-delete" | "revert-item"
        ) {
            continue;
        }
        let s = Store::new();
        let is_write = case.get("write_op").is_some() || command == "write";
        let request = if is_write {
            s.write_request(command)
        } else {
            match command {
                "inspect" => json!({"source":"# Synthetic\n\nText."}),
                "map" => json!({"path":WIDGETS}),
                "get" => json!({"path":WIDGETS,"select":{"kind":"id","id":s.id()}}),
                "find" => json!({"path":WIDGETS,"text":"First"}),
                "query" => json!({"collection":"actions"}),
                "locate" => json!({"collections":["actions"],"ids":[s.id()]}),
                "doctor" | "status" | "prune-snapshot" => json!({}),
                "analyze" => Store::query(),
                "run-view" => json!({"view":"report"}),
                "export" => json!({"bundle":"snapshot","query":Store::query()}),
                "replay" => {
                    s.ok(
                        "export",
                        json!({"bundle":"snapshot","query":Store::query()}),
                    );
                    json!({"bundle":"snapshot"})
                }
                "drilldown" => {
                    let report = s.ok("analyze", Store::query());
                    json!({"query":Store::query(),"fingerprint":report["fingerprint"],"group":report["groups"][0]["key"],"measure":"n"})
                }
                "archive-mkdir" => json!({"path":"archive/new"}),
                "create" => json!({"path":"tracking/new.md","content":"# New\n"}),
                "adopt" => {
                    s.commit_mode();
                    std::fs::write(
                        s.root.join(WIDGETS),
                        read(&s.root, WIDGETS) + "\nAdded text.\n",
                    )
                    .unwrap();
                    json!({"path":WIDGETS})
                }
                "commit-pending" => {
                    s.commit_mode();
                    json!({})
                }
                "item-log" => json!({"path":WIDGETS,"collection":"actions","id":s.id()}),
                _ => panic!("missing command: {command}"),
            }
        };
        if is_write {
            let mut preview = request.clone();
            preview["preview"] = json!(true);
            record(
                &mut observed,
                command,
                "preview",
                rivet(&s.root, command, preview),
                0,
            );
            let committed = Store::new();
            let req = committed.write_request(command);
            committed.commit_mode();
            record(
                &mut observed,
                command,
                "committed",
                rivet(&committed.root, command, req),
                0,
            );
        }
        record(
            &mut observed,
            command,
            "success",
            rivet(&s.root, command, request.clone()),
            0,
        );
        // A stale guard reaches the write planner, rather than failing JSON decoding.
        let mut refusal = request;
        if is_write {
            if command == "write" {
                refusal["ops"][0]["guard"] = json!("stale");
            } else {
                refusal["guard"] = json!("stale");
            }
        } else {
            match command {
                "inspect" => refusal["source"] = json!(false),
                "map" | "get" | "find" | "adopt" => refusal["path"] = json!("missing.md"),
                "item-log" => refusal["path"] = json!("../outside.md"),
                "query" | "analyze" => refusal["collection"] = json!("missing"),
                "locate" => refusal["collections"] = json!(["missing"]),
                "run-view" => refusal["view"] = json!("missing"),
                "export" | "replay" => refusal["bundle"] = json!("../bad"),
                "drilldown" => refusal["fingerprint"] = json!("stale"),
                "archive-mkdir" => refusal["path"] = json!("outside/month"),
                "create" => refusal["path"] = json!(WIDGETS),
                "doctor" | "status" | "prune-snapshot" | "commit-pending" => {
                    std::fs::rename(s.root.join(".rivet"), s.root.join(".metadata-disabled"))
                        .unwrap();
                }
                _ => unreachable!(),
            }
        }
        record(
            &mut observed,
            command,
            "refusal",
            rivet(&s.root, command, refusal),
            if command == "inspect" { 1 } else { 2 },
        );
    }
    special_responses(&mut observed);
    let expected: BTreeMap<String, Value> =
        serde_json::from_str(include_str!("fixtures/response-contract.json")).unwrap();
    // Keep the public command inventory tied to the request contract plus init.
    let mut commands: BTreeSet<_> = requests
        .iter()
        .map(|c| c["command"].as_str().unwrap().to_owned())
        .collect();
    commands.insert("init".into());
    assert_eq!(observed.keys().cloned().collect::<BTreeSet<_>>(), commands);
    assert_eq!(
        observed.keys().collect::<Vec<_>>(),
        expected.keys().collect::<Vec<_>>()
    );
    for (command, response) in observed {
        let cases = expected[&command].as_object().unwrap();
        assert_eq!(
            response.as_object().unwrap().keys().collect::<Vec<_>>(),
            cases.keys().collect::<Vec<_>>(),
            "{command}: response cases changed"
        );
        for (case, want) in cases {
            let mut got = response[case].clone();
            let mut want = want.clone();
            // The documented slow-commit hint depends on elapsed Git time.
            // Only explicitly named optional keys may vary; all others are exact.
            if let Some(optional) = want.as_object_mut().unwrap().remove("optional_commit") {
                got["commit"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|key| !optional.as_array().unwrap().contains(key));
            }
            assert_eq!(got, want, "{command}/{case}: response contract changed");
        }
    }
}

fn special_responses(out: &mut BTreeMap<String, Value>) {
    use move_fixture::{A, MoveStore};
    let s = MoveStore::new("tight", false);
    let req = s.request();
    record(out, "move", "success", s.run("move", req.clone(), &[]), 0);
    record(out, "move", "unchanged", s.run("move", req, &[]), 0);
    let s = MoveStore::new("tight", false);
    let mut bad = s.request();
    bad["guard"] = json!("stale");
    record(out, "move", "refusal", s.run("move", bad, &[]), 2);
    let s = Store::new();
    s.commit_mode();
    let id = s.id();
    let item = s.selected(json!({"kind":"id","id":id}));
    let select = json!({"kind":"heading_path","path":["Archive","Closed"]});
    let dest = s.ok(
        "get",
        json!({"path":"archive/month/closed.md","select":select}),
    );
    let req = json!({"source":WIDGETS,"id":id,"guard":item["revision"],"path":"archive/month/closed.md","select":select,"destination_guard":dest["revision"]});
    record(
        out,
        "archive-copy",
        "success",
        rivet(&s.root, "archive-copy", req.clone()),
        0,
    );
    let mut bad = req;
    bad["guard"] = json!("stale");
    record(
        out,
        "archive-copy",
        "refusal",
        rivet(&s.root, "archive-copy", bad),
        2,
    );
    let parent = read(&s.root, WIDGETS);
    s.ok("delete",json!({"path":WIDGETS,"select":{"kind":"id","id":id},"guard":item["revision"],"require_commit":true}));
    let message = s.git(&["log", "-1", "--format=%B"]);
    let encoded = message
        .lines()
        .find_map(|l| l.strip_prefix("Rivet-Delete: "))
        .unwrap();
    let receipt = markrivet_core::delete_receipt::DeleteReceipt::decode(encoded).unwrap();
    let mut req = json!({"parent":parent,"candidate":read(&s.root,WIDGETS),"receipt":receipt});
    record(
        out,
        "verify-delete",
        "success",
        rivet(&s.root, "verify-delete", req.clone()),
        0,
    );
    req["candidate"] = json!("tampered");
    record(
        out,
        "verify-delete",
        "refusal",
        rivet(&s.root, "verify-delete", req),
        2,
    );
    let s = MoveStore::new("tight", false);
    let id = move_fixture::ID;
    let first = s.ok("get", json!({"path":A,"select":{"kind":"id","id":id}}));
    s.ok("set",json!({"path":A,"select":{"kind":"id","id":id},"guard":first["revision"],"content":"[x] changed","allow_drop":true}));
    let history = s.ok("item-log", json!({"path":A,"collection":"actions","id":id}));
    let req = json!({"path":A,"collection":"actions","id":id,"history_tip":history["history_tip"],"guard":history["restore_guard"]});
    record(
        out,
        "revert-item",
        "success",
        s.run("revert-item", req.clone(), &[]),
        0,
    );
    let mut bad = req;
    bad["guard"] = json!("stale");
    record(
        out,
        "revert-item",
        "refusal",
        s.run("revert-item", bad, &[]),
        2,
    );
    let root = scratch("response-init");
    record(out, "init", "success", rivet(&root, "init", json!({})), 0);
    // init is idempotent; a regular file where the metadata directory belongs refuses.
    let root = scratch("response-init-refusal");
    std::fs::write(root.join(".rivet"), "blocked").unwrap();
    record(out, "init", "refusal", rivet(&root, "init", json!({})), 2);
}
