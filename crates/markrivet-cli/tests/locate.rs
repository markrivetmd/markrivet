//! `locate`: which file and line carries a stay id, over the files `query`
//! with `ready` reads and with its choice of carrier (usage.md § locate).
mod common;
use common::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const ALPHA: &str = "tracking/TRACKING_ALPHA.md";
const BETA: &str = "tracking/TRACKING_BETA.md";
const PLAN: &str = "plans/PLAN_GAMMA.md";
const NOTES: &str = "notes/NOTES.md";
const ARCHIVE: &str = "archive/2026-09/ALPHA_CLOSED_ITEMS_2026-09.md";
const OLDER: &str = "archive/2026-08/ALPHA_CLOSED_ITEMS_2026-08.md";
const HISTORY: &str = "archive/2026-09/history/ALPHA_HISTORY_2026-09.md";

/// Two collections of the same schema, `actions` with an archive, and one
/// section archive binding that also takes sections from `notes/`.
fn locate_project(name: &str) -> PathBuf {
    let root = project(name);
    std::fs::remove_dir_all(root.join("tracking")).unwrap();
    std::fs::write(
        root.join(".rivet/schemas/waits-action.json"),
        json!({"id": "waits-action", "version": 1, "item": "checkbox", "fields": {
            "done": {"type": "boolean", "from": "checkbox"},
            "title": {"type": "string", "from": "title"},
            "context": {"type": "string", "from": "text"},
            "waits": {"type": "string", "from": "label", "label": "Waits"}}})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        root.join(".rivet/project.json"),
        json!({
            "collections": {
                "actions": {"schema": "waits-action@1", "files": ["tracking/TRACKING_*.md"],
                            "section": "Action", "level": 2,
                            "archive": ["archive/*/*_CLOSED_ITEMS_*.md"]},
                "plans": {"schema": "waits-action@1", "files": ["plans/PLAN_*.md"],
                          "section": "Action", "level": 2}},
            "section_archives": {"history": {
                "files": ["tracking/TRACKING_*.md", "notes/*.md"],
                "archive": ["archive/*/history/*_HISTORY_*.md"]}}})
        .to_string(),
    )
    .unwrap();
    put(&root, ALPHA, "");
    root
}

/// One file with `body` as its Action section, which starts on line 5.
fn put(root: &Path, path: &str, body: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("# File\n\n## Action\n\n{body}\n")).unwrap();
}

/// A task with an item stay. A marker without a `subhash` names the whole list.
fn task(mark: &str, title: &str, id: &str) -> String {
    format!("- [{mark}] **{title}.** Text. <!-- stay:{id} subhash=sha256:111111111111 -->\n")
}

fn locate(root: &Path, collections: &[&str], ids: &[&str]) -> Value {
    let (code, out) = rivet(
        root,
        "locate",
        json!({"collections": collections, "ids": ids}),
    );
    assert_eq!(code, 0, "{out}");
    out
}

fn carrier(path: &str, line: usize, archived: bool, kind: &str) -> Value {
    json!({"path": path, "line": line, "archived": archived, "kind": kind})
}

/// The request and response under usage.md § locate, run on the files that
/// section describes.
#[test]
fn the_documented_example_is_the_one_returned() {
    let root = locate_project("locate-documented");
    put(
        &root,
        ALPHA,
        &(task(" ", "Ship", "Ship0001") + &task(" ", "Order", "Twice001")),
    );
    put(&root, BETA, &task(" ", "Order", "Twice001"));
    put(&root, ARCHIVE, &task("x", "Audit", "Audit001"));
    let usage = include_str!("../../../docs/usage.md");
    let blocks: Vec<Value> = usage
        .split_once("### `locate`")
        .unwrap()
        .1
        .split("```json\n")
        .skip(1)
        .take(2)
        .map(|b| serde_json::from_str(b.split_once("\n```").unwrap().0).unwrap())
        .collect();
    let before = fixture_bytes(&root);
    let (code, out) = rivet(&root, "locate", blocks[0].clone());
    assert_eq!(code, 0, "{out}");
    assert_eq!(out, blocks[1]);
    assert_eq!(before, fixture_bytes(&root), "locate writes nothing");
}

/// No item here has a wait, which `ready` would need and `locate` does not.
#[test]
fn a_live_unit_an_archived_one_and_a_missing_one_are_told_apart() {
    let root = locate_project("locate-found");
    put(
        &root,
        ALPHA,
        &(task(" ", "First", "First001") + &task("x", "Second", "Second01")),
    );
    put(&root, ARCHIVE, &task("x", "Pruned", "Pruned01"));
    put(&root, HISTORY, &task("x", "Logged", "Logged01"));
    let out = locate(
        &root,
        &["actions"],
        &["Second01", "Pruned01", "Logged01", "Missing1", "Second01"],
    );
    assert_eq!(
        out["ids"],
        json!({
            "Second01": carrier(ALPHA, 6, false, "item"),
            "Pruned01": carrier(ARCHIVE, 5, true, "item"),
            "Logged01": carrier(HISTORY, 5, true, "item"),
            "Missing1": {"problem": "dangling"},
        })
    );
    assert_eq!(out["unread"], json!([]));
    assert_eq!(out["diagnostics"], json!([]));
    assert_eq!(locate(&root, &["actions"], &[])["ids"], json!({}));
}

#[test]
fn a_live_unit_takes_precedence_over_its_archived_copy() {
    let root = locate_project("locate-live-first");
    for live in [ALPHA, NOTES] {
        for copy in [ARCHIVE, HISTORY] {
            put(&root, live, &task(" ", "Moving", "Moving01"));
            put(&root, copy, &task("x", "Moving", "Moving01"));
            let out = locate(&root, &["actions"], &["Moving01"]);
            assert_eq!(
                out["ids"]["Moving01"],
                carrier(live, 5, false, "item"),
                "{copy}"
            );
            // The source is gone: the copy answers.
            put(&root, live, "");
            let out = locate(&root, &["actions"], &["Moving01"]);
            assert_eq!(
                out["ids"]["Moving01"],
                carrier(copy, 5, true, "item"),
                "{live}"
            );
            put(&root, copy, "");
        }
    }
    // Whatever its kind: a live section is not passed over for an archived task.
    put(&root, ALPHA, "## Moving\n<!-- stay:Moving01 -->");
    put(&root, ARCHIVE, &task("x", "Moving", "Moving01"));
    assert_eq!(
        locate(&root, &["actions"], &["Moving01"])["ids"]["Moving01"],
        carrier(ALPHA, 5, false, "section")
    );
}

#[test]
fn an_ambiguous_id_names_every_carrier() {
    let root = locate_project("locate-ambiguous");
    let twice = task(" ", "Twice", "Twice001");
    put(&root, ALPHA, &format!("Intro.\n\n{twice}"));
    put(&root, BETA, &twice);
    // An archived copy is not a choice while live units carry the id.
    put(&root, ARCHIVE, &twice);
    let at = |path: &str, line: usize| json!({"path": path, "line": line});
    let ids = |root: &Path| locate(root, &["actions"], &["Twice001"])["ids"]["Twice001"].clone();
    assert_eq!(
        ids(&root),
        json!({"problem": "ambiguous", "carriers": [at(ALPHA, 7), at(BETA, 5)]})
    );
    // With no live unit, two archived ones are ambiguous too.
    put(&root, ALPHA, "");
    put(&root, BETA, "");
    put(&root, OLDER, &twice);
    assert_eq!(
        ids(&root),
        json!({"problem": "ambiguous", "carriers": [at(OLDER, 5), at(ARCHIVE, 5)]})
    );
    // A heading whose `{#id}` disagrees with its stay, beside the real item.
    put(
        &root,
        ALPHA,
        &format!("{twice}\n## Log {{#Twice001}}\n<!-- stay:LogLog01 -->"),
    );
    let out = locate(&root, &["actions"], &["Twice001", "LogLog01"]);
    assert_eq!(
        out["ids"]["Twice001"],
        json!({"problem": "ambiguous",
               "carriers": [at(ALPHA, 7), at(ALPHA, 5), at(OLDER, 5), at(ARCHIVE, 5)]})
    );
    assert_eq!(
        out["ids"]["LogLog01"],
        json!({"problem": "ambiguous", "carriers": [at(ALPHA, 7)]})
    );
}

/// Only a direct item of a top-level list is an `item`, whatever its box.
#[test]
fn kind_names_the_unit_the_stay_addresses() {
    let root = locate_project("locate-kinds");
    let sub = "subhash=sha256:111111111111";
    put(
        &root,
        ALPHA,
        &format!(
            "{}{}- plain <!-- stay:Plain001 {sub} -->\n  - [ ] nested <!-- stay:Nested01 {sub} -->\n<!-- stay:WholeLst -->\n\nA paragraph.\n<!-- stay:Block001 -->\n\n## Log\n<!-- stay:Section1 -->",
            task(" ", "Open", "Open0001"),
            task("-", "Dropped", "Dropped1"),
        ),
    );
    let want = [
        ("Open0001", 5, "item"),
        ("Dropped1", 6, "item"),
        ("Plain001", 7, "item"),
        ("Nested01", 8, "loose"),
        ("WholeLst", 5, "list"),
        ("Block001", 11, "block"),
        ("Section1", 14, "section"),
    ];
    let ids: Vec<&str> = want.iter().map(|(id, ..)| *id).collect();
    let out = locate(&root, &["actions"], &ids);
    for (id, line, kind) in want {
        assert_eq!(
            out["ids"][id],
            carrier(ALPHA, line, false, kind),
            "{id}: {out}"
        );
    }
}

/// Each path in scope that was not read is named, whatever it is to the
/// collection, and the ids in the other files still answer.
#[test]
fn a_file_that_cannot_be_read_is_named() {
    for unread in [BETA, NOTES, ARCHIVE, HISTORY] {
        let root = locate_project("locate-unread");
        put(&root, ALPHA, &task(" ", "First", "First001"));
        put(
            &root,
            unread,
            &format!("{}lone\rCR", task(" ", "Hidden", "Hidden01")),
        );
        let out = locate(&root, &["actions"], &["First001", "Hidden01"]);
        assert_eq!(out["unread"], json!([unread]));
        assert_eq!(
            out["ids"],
            json!({"First001": carrier(ALPHA, 5, false, "item"),
                   "Hidden01": {"problem": "dangling"}})
        );
        let why = out["diagnostics"].as_array().unwrap();
        assert_eq!(why.len(), 1, "{out}");
        assert_eq!(why[0]["path"], unread);
        assert_eq!(why[0]["code"], "unsupported_syntax");
    }

    // Names the walk will not follow, one that two bindings select and one only
    // a section archive does, and a file that is not UTF-8.
    let root = locate_project("locate-unlisted");
    let link = "tracking/TRACKING_LINK.md";
    std::fs::create_dir_all(root.join("notes")).unwrap();
    for link in [link, "notes/LINK.md"] {
        std::os::unix::fs::symlink(root.join(ALPHA), root.join(link)).unwrap();
    }
    std::fs::write(root.join(BETA), b"# File\n\xff\n").unwrap();
    let out = locate(&root, &["actions"], &["First001"]);
    assert_eq!(out["unread"], json!(["notes/LINK.md", BETA, link]));
    assert_eq!(out["diagnostics"].as_array().unwrap().len(), 3, "{out}");
}

/// An excluded file does not answer, and `unread` errs towards naming a path:
/// an excluded symlink is listed, and a name that is not UTF-8 by its directory.
#[test]
fn an_excluded_file_is_not_read_and_an_unlistable_name_is_reported() {
    let root = locate_project("locate-excluded");
    std::fs::write(
        root.join(".rivet/schemas/page.json"),
        json!({"id": "page", "version": 1, "item": "file", "fields": {
            "status": {"type": "string", "from": "key", "key": "status"}}})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        root.join(".rivet/project.json"),
        json!({"collections": {"pages": {"schema": "page@1", "files": ["pages/*.md"],
               "exclude_files": ["pages/old*.md"]}}})
        .to_string(),
    )
    .unwrap();
    // Frontmatter counts towards the line.
    std::fs::create_dir_all(root.join("pages")).unwrap();
    std::fs::write(
        root.join("pages/new.md"),
        "---\nstatus: active\n---\n\n## Kept\n<!-- stay:Kept0001 -->\n",
    )
    .unwrap();
    put(&root, "pages/old.md", &task(" ", "Old", "OldOld01"));
    let out = locate(&root, &["pages"], &["Kept0001", "OldOld01"]);
    assert_eq!(
        out["ids"],
        json!({"Kept0001": carrier("pages/new.md", 5, false, "section"),
               "OldOld01": {"problem": "dangling"}})
    );
    assert_eq!(out["unread"], json!([]));

    std::os::unix::fs::symlink(root.join(ALPHA), root.join("pages/old-link.md")).unwrap();
    let out = locate(&root, &["pages"], &["Kept0001"]);
    assert_eq!(out["unread"], json!(["pages/old-link.md"]));

    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::OsStr::from_bytes(b"\xff.md");
        std::fs::write(root.join("pages").join(name), "# Page\n").unwrap();
        let out = locate(&root, &["pages"], &["Kept0001"]);
        assert_eq!(out["unread"], json!(["pages", "pages/old-link.md"]));
    }
}

#[test]
fn only_the_named_collections_are_read() {
    let root = locate_project("locate-collections");
    put(
        &root,
        ALPHA,
        &(task(" ", "First", "First001") + &task(" ", "Both", "Both0001")),
    );
    put(
        &root,
        PLAN,
        &(task(" ", "Planned", "Planned1") + &task(" ", "Both", "Both0001")),
    );
    let ids = ["First001", "Planned1", "Both0001"];
    let first = carrier(ALPHA, 5, false, "item");
    let planned = carrier(PLAN, 5, false, "item");

    // The other collection's file neither answers nor makes an id ambiguous,
    // and one it cannot read is not this lookup's.
    let out = locate(&root, &["actions"], &ids);
    assert_eq!(
        out["ids"],
        json!({"First001": first, "Planned1": {"problem": "dangling"},
               "Both0001": carrier(ALPHA, 6, false, "item")})
    );
    put(&root, "plans/PLAN_BROKEN.md", "lone\rCR");
    assert_eq!(locate(&root, &["actions"], &ids), out);

    let out = locate(&root, &["actions", "plans", "actions"], &ids);
    assert_eq!(
        out["ids"],
        json!({"First001": first, "Planned1": planned,
               "Both0001": {"problem": "ambiguous", "carriers": [
                   {"path": PLAN, "line": 6}, {"path": ALPHA, "line": 6}]}})
    );
    assert_eq!(out["unread"], json!(["plans/PLAN_BROKEN.md"]));

    // A file one named collection archives and another selects is live.
    let config = read(&root, ".rivet/project.json").replace(
        r#"["plans/PLAN_*.md"]"#,
        r#"["plans/PLAN_G*.md","archive/*/*_CLOSED_ITEMS_*.md"]"#,
    );
    std::fs::write(root.join(".rivet/project.json"), config).unwrap();
    put(&root, ARCHIVE, &task("x", "Pruned", "Pruned01"));
    for (named, archived) in [(vec!["actions"], true), (vec!["actions", "plans"], false)] {
        assert_eq!(
            locate(&root, &named, &["Pruned01"])["ids"]["Pruned01"],
            carrier(ARCHIVE, 5, archived, "item")
        );
    }
}

#[test]
fn a_request_it_cannot_answer_is_refused() {
    let root = locate_project("locate-refused");
    put(&root, ALPHA, &task(" ", "First", "First001"));
    let ids = |n: usize| -> Vec<String> { (0..n).map(|i| format!("Id{i:06}")).collect() };
    for (request, code) in [
        (
            json!({"collections": [], "ids": ["First001"]}),
            "invalid_request",
        ),
        (
            json!({"collections": ["nope"], "ids": ["First001"]}),
            "invalid_schema",
        ),
        (
            json!({"collections": ["actions"], "ids": ids(5001)}),
            "limit_exceeded",
        ),
    ] {
        let (exit, out) = rivet(&root, "locate", request);
        assert_eq!(exit, 2, "{out}");
        assert_eq!(out["error"]["code"], code, "{out}");
    }
    let (exit, out) = rivet(
        &root,
        "locate",
        json!({"collections": ["actions"], "ids": ids(5000)}),
    );
    assert_eq!(exit, 0, "{out}");
    assert_eq!(out["ids"].as_object().unwrap().len(), 5000);
}

/// Every `item:` wait on one fixture, asked of both commands: `locate` names
/// the unit `ready` followed or refused, before and after a file goes unread.
#[test]
fn locate_and_ready_choose_the_same_carrier() {
    let root = locate_project("locate-ready");
    let sub = "subhash=sha256:111111111111";
    let blockers = [
        "OpenItem", "DoneItem", "Dropped1", "Nested01", "WholeLst", "Section1", "Block001",
        "LiveCopy", "LiveSect", "NoteCopy", "Pruned01", "Logged01", "TwoLive1", "TwoGone1",
        "Heading1", "HeadStay", "PlanOnly", "Missing1", "Loop0001",
    ];
    let waiting: String = blockers
        .iter()
        .enumerate()
        .map(|(i, id)| {
            format!(
                "- [ ] **Wait {i}.** Text.\n  **Waits**: item:{id} <!-- stay:Wait{i:04} {sub} -->\n"
            )
        })
        .collect();
    put(&root, "tracking/TRACKING_WAITS.md", &waiting);
    put(
        &root,
        ALPHA,
        &format!(
            "{}{}{}{}{}- [ ] **Loop.** Text.\n  **Waits**: item:Loop0001 <!-- stay:Loop0001 {sub} -->\n- [ ] **Parent.** Text.\n  - [x] nested <!-- stay:Nested01 {sub} -->\n<!-- stay:WholeLst -->\n\nText.\n<!-- stay:Block001 -->\n\n## Log\n<!-- stay:Section1 -->\n\n## Live\n<!-- stay:LiveSect -->\n\n## Old {{#Heading1}}\n<!-- stay:HeadStay -->",
            task(" ", "Open", "OpenItem"),
            task("x", "Done", "DoneItem"),
            task("-", "Dropped", "Dropped1"),
            task(" ", "Live", "LiveCopy"),
            task("x", "Two", "TwoLive1"),
        ),
    );
    put(&root, BETA, &task("x", "Two", "TwoLive1"));
    put(&root, NOTES, &task(" ", "Note", "NoteCopy"));
    put(&root, PLAN, &task("x", "Plan", "PlanOnly"));
    put(
        &root,
        ARCHIVE,
        &(task("x", "Live", "LiveCopy")
            + &task("x", "Live", "LiveSect")
            + &task("x", "Pruned", "Pruned01")
            + &task("x", "Two", "TwoGone1")),
    );
    put(&root, OLDER, &task("x", "Two", "TwoGone1"));
    put(
        &root,
        HISTORY,
        &(task("x", "Note", "NoteCopy") + &task("x", "Logged", "Logged01")),
    );

    for broken in [false, true] {
        if broken {
            put(&root, "notes/BROKEN.md", "lone\rCR");
        }
        let (code, out) = rivet(
            &root,
            "query",
            json!({"collection": "actions", "limit": 1000, "ready": {"field": "waits",
                   "include": ["ready", "waiting", "condition", "unlabelled", "unresolved"]}}),
        );
        assert_eq!(code, 0, "{out}");
        assert_eq!(out["truncated"], false);
        let why: BTreeMap<&str, &str> = out["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| d["code"] == "unresolved_wait")
            .map(|d| (d["id"].as_str().unwrap(), d["message"].as_str().unwrap()))
            .collect();
        let found = locate(&root, &["actions"], &blockers);
        assert_eq!(found["unread"] != json!([]), broken);
        let mut compared = BTreeMap::new();
        for item in out["items"].as_array().unwrap() {
            let wait = &item["wait"];
            let Some(id) = wait["value"].as_str().and_then(|v| v.strip_prefix("item:")) else {
                continue;
            };
            let answer = &found["ids"][id];
            if let Some(on) = wait.get("on") {
                assert_eq!(on["id"], id);
                for key in ["path", "line", "archived"] {
                    assert_eq!(on[key], answer[key], "{id}: {wait} {answer}");
                }
                assert_eq!(answer["kind"], "item", "{id}");
                *compared.entry("on").or_insert(0) += 1;
                continue;
            }
            let reason = wait["reason"].as_str().unwrap();
            match reason {
                "dangling" => assert_eq!(answer, &json!({"problem": "dangling"}), "{id}"),
                // The message lists the same places, a heading's by file alone;
                // nothing else here carries a heading's disagreeing ids.
                "ambiguous" => {
                    assert_eq!(answer["problem"], reason, "{id}");
                    let message = why[item["id"].as_str().unwrap()];
                    let (_, listed) = message
                        .split_once("more than once: ")
                        .or_else(|| message.split_once(", in "))
                        .unwrap();
                    let places: Vec<String> = answer["carriers"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|c| match id {
                            "Heading1" | "HeadStay" => c["path"].as_str().unwrap().to_string(),
                            _ => format!("{}:{}", c["path"].as_str().unwrap(), c["line"]),
                        })
                        .collect();
                    assert_eq!(places.join(", "), listed, "{id}: {message}");
                }
                // No `on` here, but the message names the unit it refused.
                "not_an_item" | "unread" => {
                    let at = format!(
                        "{}:{}",
                        answer["path"].as_str().unwrap(),
                        answer["line"].as_u64().unwrap()
                    );
                    let message = why[item["id"].as_str().unwrap()];
                    assert!(message.contains(&at), "{id}: {message} {answer}");
                }
                other => panic!("{id}: {other}"),
            }
            *compared.entry(reason).or_insert(0) += 1;
        }
        // The loop item waits on itself and is one more `on`.
        let mut want = BTreeMap::from([
            ("on", 8),
            ("not_an_item", 6),
            ("ambiguous", 4),
            ("dangling", 2),
        ]);
        if broken {
            want.insert("on", 7);
            want.insert("unread", 1);
        }
        assert_eq!(compared, want, "{out}");
    }
}
