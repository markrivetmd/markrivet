use super::*;

fn request(s: &Store, id: &str, typed: bool) -> (&'static str, Value) {
    let (code, got) = s.run(
        "get",
        json!({"path":WIDGETS,"select":{"kind":"id","id":id}}),
        &[],
    );
    assert_eq!(code, 0, "{got}");
    if typed {
        (
            "update-item",
            json!({"path":WIDGETS,"collection":"actions","id":id,
            "guard":got["typed"]["actions"]["revision"],"set":{"done":true}}),
        )
    } else {
        (
            "set",
            set_item(
                id,
                got["revision"].as_str().unwrap(),
                "[x] **Ship the widget.** Winner.",
            ),
        )
    }
}

fn expected_writer(s: &Store, commit: &str) -> Value {
    let author = s.git(&["show", "-s", "--format=%an <%ae>", commit]);
    let time = s.git(&["show", "-s", "--format=%ct", commit]);
    json!({"commit":commit,"author":author.trim(),"time":time.trim().parse::<i64>().unwrap()})
}

#[test]
fn stale_writer_sees_the_locked_winners_attribution_only_in_commit_mode() {
    for typed in [false, true] {
        for enabled in [false, true] {
            let s = Store::new(&format!("conflict-race-{typed}-{enabled}"), "refuse");
            if !enabled {
                s.configure(json!({"commit":"off"}));
            }
            let ids = s.items();
            let (command, mut winner) = request(&s, &ids[0], typed);
            let mut loser = winner.clone();
            // Exercise the stale guard after the winner finishes, allowing
            // for a loaded host while its bounded Git children complete.
            loser["lock_timeout_ms"] = json!(60_000);
            winner["session"] = json!("winning-session");
            let before = read(&s.root, WIDGETS);
            let sibling = item_guard(&s.root, WIDGETS, &ids[1]);
            let pause = Pause::new(&s.root, "planned");
            let first = s.spawn(command, &winner, &[pause.env()]);
            pause.wait();
            let second = s.spawn(command, &loser, &[]);
            pause.release();
            let (code, won) = finish(first);
            assert_eq!(code, 0, "{won}");
            if enabled {
                assert_eq!(won["commit"]["status"], "committed", "{won}");
            }
            let (code, lost) = finish(second);
            assert_eq!(code, 2, "{lost}");
            assert_eq!(lost["error"]["code"], "guard_conflict", "{lost}");
            let fields: Vec<Value> = serde_json::from_str(include_str!(
                "../../../markrivet-core/tests/fixtures/request-contract.json"
            ))
            .unwrap();
            let contract =
                &fields.iter().find(|c| c["command"] == "write").unwrap()["guard_conflict"];
            for key in contract["required"].as_array().unwrap() {
                assert!(lost["error"].get(key.as_str().unwrap()).is_some(), "{lost}");
            }
            if enabled {
                let expected = expected_writer(&s, won["commit"]["sha"].as_str().unwrap());
                assert_eq!(lost["error"]["current_writer"], expected, "{lost}");
                for key in contract["current_writer"].as_array().unwrap() {
                    assert!(expected.get(key.as_str().unwrap()).is_some());
                }
            } else {
                assert!(lost["error"].get("current_writer").is_none(), "{lost}");
            }
            let after = read(&s.root, WIDGETS);
            assert_ne!(after, before);
            assert_eq!(item_guard(&s.root, WIDGETS, &ids[1]), sibling);
            // Replay changes neither the winning bytes nor Git or receipts.
            let head = s.head();
            let receipts = s.receipts();
            let (code, replay) = s.run(command, loser, &[]);
            assert_eq!(code, 2, "{replay}");
            assert_eq!(read(&s.root, WIDGETS), after);
            assert_eq!(s.head(), head);
            assert_eq!(s.receipts(), receipts);
        }
    }
}

#[test]
fn attribution_skips_sibling_commits_and_uses_the_latest_return_to_a_revision() {
    let s = Store::new("conflict-siblings", "refuse");
    let ids = s.items();
    let (command, stale) = request(&s, &ids[0], false);
    let original = s
        .run(
            "get",
            json!({"path":WIDGETS,"select":{"kind":"id","id":ids[0]}}),
            &[],
        )
        .1;
    let (_, first) = s.run(command, stale.clone(), &[]);
    assert_eq!(first["commit"]["status"], "committed", "{first}");
    let (_, sibling) = s.set(&ids[1], "[x] **Other item.** Unrelated writer.", &[]);
    assert_eq!(sibling["commit"]["status"], "committed", "{sibling}");
    let (_, lost) = s.run(command, stale.clone(), &[]);
    assert_eq!(
        lost["error"]["current_writer"],
        expected_writer(&s, first["commit"]["sha"].as_str().unwrap())
    );
    s.set(&ids[0], original["content"].as_str().unwrap(), &[]);
    let (_, newest) = s.run(command, stale.clone(), &[]);
    assert_eq!(newest["commit"]["status"], "committed", "{newest}");
    let (code, lost) = s.run(command, stale, &[]);
    assert_eq!(code, 2, "{lost}");
    assert_eq!(
        lost["error"]["current_writer"],
        expected_writer(&s, newest["commit"]["sha"].as_str().unwrap())
    );
}

#[test]
fn attribution_failure_and_uncommitted_edits_preserve_the_original_refusal() {
    let s = Store::new("conflict-unavailable", "skip");
    let id = s.items()[0].clone();
    let (command, stale) = request(&s, &id, false);
    let (_, won) = s.run(command, stale.clone(), &[]);
    assert_eq!(won["commit"]["status"], "committed", "{won}");
    let before = read(&s.root, WIDGETS);
    let head = s.head();
    let wrapper = s.script(
        "unreadable-history",
        "case \"$*\" in *\" cat-file \"*) exit 1;; esac\nexec git \"$@\"",
    );
    let (code, lost) = s.run(command, stale.clone(), &[wrapper]);
    assert_eq!(code, 2, "{lost}");
    assert_eq!(lost["error"]["code"], "guard_conflict");
    assert!(lost["error"].get("current_writer").is_none(), "{lost}");
    assert_eq!(read(&s.root, WIDGETS), before);
    assert_eq!(s.head(), head);
    std::fs::write(
        s.root.join(WIDGETS),
        before.replace("Winner.", "Outside edit."),
    )
    .unwrap();
    let dirty = read(&s.root, WIDGETS);
    let (code, lost) = s.run(command, stale, &[]);
    assert_eq!(code, 2, "{lost}");
    assert!(lost["error"].get("current_writer").is_none(), "{lost}");
    assert_eq!(read(&s.root, WIDGETS), dirty);
    assert_eq!(s.head(), head);
}

#[test]
fn typed_attribution_accounts_for_the_schema_revision() {
    let s = Store::new("conflict-schema", "refuse");
    let id = s.items()[0].clone();
    let (command, stale) = request(&s, &id, true);
    let schema = s.root.join(".rivet/schemas/tracker-action.json");
    let bytes = std::fs::read_to_string(&schema).unwrap() + "\n";
    std::fs::write(schema, bytes).unwrap();
    s.git(&["add", ".rivet/schemas/tracker-action.json"]);
    s.git(&["commit", "-qm", "Change schema description"]);
    let head = s.head();
    let (code, lost) = s.run(command, stale, &[]);
    assert_eq!(code, 2, "{lost}");
    assert_eq!(
        lost["error"]["current_writer"],
        expected_writer(&s, &head),
        "{lost}"
    );
}

#[test]
fn attribution_is_bounded_by_history_and_object_size() {
    for oversized in [false, true] {
        let s = Store::new(&format!("conflict-budget-{oversized}"), "refuse");
        let id = s.items()[0].clone();
        let (command, stale) = request(&s, &id, false);
        let (_, won) = s.run(command, stale.clone(), &[]);
        assert_eq!(won["commit"]["status"], "committed", "{won}");
        let tree = s.git(&["rev-parse", "HEAD^{tree}"]).trim().to_string();
        let mut head = s.head();
        if oversized {
            head = s
                .git_stdin(
                    &["commit-tree", &tree, "-p", &head],
                    &"x".repeat(1024 * 1024 + 1),
                )
                .trim()
                .into();
        } else {
            for _ in 0..65 {
                head = s
                    .git_stdin(
                        &["commit-tree", &tree, "-p", &head],
                        "Unrelated empty commit\n",
                    )
                    .trim()
                    .into();
            }
        }
        s.git(&["update-ref", "HEAD", &head]);
        let before = read(&s.root, WIDGETS);
        let logging = s.logging("budget");
        let (code, lost) = s.run(command, stale, &[logging]);
        assert_eq!(code, 2, "{lost}");
        assert_eq!(lost["error"]["code"], "guard_conflict");
        assert!(lost["error"].get("current_writer").is_none(), "{lost}");
        assert!(
            s.logged("budget")
                .lines()
                .filter(|l| l.contains(" cat-file commit "))
                .count()
                <= 64
        );
        assert_eq!(read(&s.root, WIDGETS), before);
        assert_eq!(s.head(), head);
    }
}

#[test]
fn attribution_cost_at_synthetic_store_size() {
    for files in [0, 1000] {
        let s = Store::new(&format!("conflict-cost-{files}"), "refuse");
        let id = s.items()[0].clone();
        let (command, stale) = request(&s, &id, false);
        if files > 0 {
            let dir = s.root.join("tracking/extra");
            std::fs::create_dir(&dir).unwrap();
            for n in 0..files {
                std::fs::write(dir.join(format!("T{n}.md")), "# Synthetic page\n").unwrap();
            }
            s.git(&["add", "tracking/extra"]);
            s.git(&["commit", "-qm", "Add synthetic pages"]);
        }
        let (_, won) = s.run(command, stale.clone(), &[]);
        assert_eq!(won["commit"]["status"], "committed", "{won}");
        let expected = expected_writer(&s, won["commit"]["sha"].as_str().unwrap());
        let logging = s.logging("cost");
        let start = std::time::Instant::now();
        let (code, lost) = s.run(command, stale, &[logging]);
        let elapsed = start.elapsed();
        assert_eq!(code, 2, "{lost}");
        assert_eq!(lost["error"]["current_writer"], expected);
        let log = s.logged("cost");
        assert!(!log.contains(" rev-list ") && !log.contains(" ls-files "));
        eprintln!(
            "attribution cost: {files} extra synthetic pages, {} Git children, {} us end-to-end refusal",
            log.lines().count(),
            elapsed.as_micros()
        );
    }
}

#[test]
fn an_ancestor_rename_does_not_get_credit_for_an_unstamped_child_revision() {
    for other in [None, Some("Other."), Some("Changed.")] {
        let s = Store::new("conflict-ancestor-rename", "refuse");
        let reused = other
            .map(|body| format!("## New\n\n### Tasks\n\n{body}\n\n"))
            .unwrap_or_default();
        std::fs::write(
            s.root.join(WIDGETS),
            format!("# Synthetic\n\n## Old\n\n### Tasks\n\nOriginal.\n\n{reused}"),
        )
        .unwrap();
        s.git(&["add", WIDGETS]);
        s.git(&["commit", "-qm", "Unstamped section fixture"]);
        let select = json!({"kind":"heading_path","path":["Old","Tasks"]});
        let (code, old) = s.run("get", json!({"path":WIDGETS,"select":select}), &[]);
        assert_eq!(code, 0, "{old}");
        let mut stale = json!({"path":WIDGETS,"select":select,"guard":old["revision"],"old":"Original.","new":"Changed."});
        let (code, changed) = s.run("replace-in-section", stale.clone(), &[]);
        assert_eq!(code, 0, "{changed}");
        let (code, current) = s.run("get", json!({"path":WIDGETS,"select":select}), &[]);
        assert_eq!(code, 0, "{current}");
        let (code, lost) = s.run("replace-in-section", stale.clone(), &[]);
        assert_eq!(code, 2, "{lost}");
        assert!(lost["error"].get("current_writer").is_none(), "{lost}");
        // C2 removes the previous occupant of New/Tasks, then renames Old
        // to New. The selected child's exact revision is unchanged.
        let mut text = read(&s.root, WIDGETS);
        if !reused.is_empty() {
            text = text.replace(&reused, "");
        }
        text = text.replacen("## Old\n", "## New\n", 1);
        std::fs::write(s.root.join(WIDGETS), text).unwrap();
        s.git(&["add", WIDGETS]);
        s.git(&["commit", "-qm", "Rename ancestor and replace its old path"]);
        stale["select"] = json!({"kind":"heading_path","path":["New","Tasks"]});
        let before = read(&s.root, WIDGETS);
        let (code, lost) = s.run("replace-in-section", stale, &[]);
        assert_eq!(code, 2, "{lost}");
        assert_eq!(lost["error"]["code"], "guard_conflict");
        assert_eq!(lost["error"]["current"], current["revision"]);
        assert!(
            lost["error"].get("current_writer").is_none(),
            "{other:?}: {lost}"
        );
        assert_eq!(read(&s.root, WIDGETS), before);
    }
}

#[test]
fn ancestor_replacement_does_not_reuse_an_unstamped_childs_origin() {
    let s = Store::new("conflict-ancestor-replacement", "refuse");
    let c0 = "# Synthetic\n\n## Old\n<!-- stay:ParentA1 hash=sha256:000000000000 -->\n\n### Tasks\n\nOriginal.\n\n## New\n<!-- stay:ParentB1 hash=sha256:000000000000 -->\n\n### Tasks\n\nBefore.\n\n";
    std::fs::write(s.root.join(WIDGETS), c0).unwrap();
    s.git(&["add", WIDGETS]);
    s.git(&["commit", "-qm", "Two ancestor identities"]);
    let child = s
        .run(
            "get",
            json!({"path":WIDGETS,"select":{"kind":"heading_path","path":["Old","Tasks"]}}),
            &[],
        )
        .1;
    let parent = s
        .run(
            "get",
            json!({"path":WIDGETS,"select":{"kind":"id","id":"ParentA1"}}),
            &[],
        )
        .1;
    assert!(child["revision"].is_string() && parent["revision"].is_string());
    std::fs::write(s.root.join(WIDGETS), c0.replace("Before.", "Changed.")).unwrap();
    s.git(&["add", WIDGETS]);
    s.git(&["commit", "-qm", "Change the other ancestors child"]);
    let other = s
        .run(
            "get",
            json!({"path":WIDGETS,"select":{"kind":"heading_path","path":["New","Tasks"]}}),
            &[],
        )
        .1;
    let c2 = "# Synthetic\n\n## New\n<!-- stay:ParentA1 hash=sha256:000000000000 -->\n\n### Tasks\n\nChanged.\n\n";
    std::fs::write(s.root.join(WIDGETS), c2).unwrap();
    s.git(&["add", WIDGETS]);
    s.git(&["commit", "-qm", "Replace the ancestor subtree"]);
    let head = s.head();
    let (code, lost) = s.run(
        "replace-in-section",
        json!({"path":WIDGETS,
        "select":{"kind":"heading_path","path":["New","Tasks"]},"guard":child["revision"],
        "old":"Original.","new":"Loser."}),
        &[],
    );
    assert_eq!(code, 2, "{lost}");
    assert_eq!(lost["error"]["code"], "guard_conflict");
    assert_eq!(lost["error"]["current"], other["revision"]);
    assert!(lost["error"].get("current_writer").is_none(), "{lost}");
    // The same history still proves the stable ancestor id's own revision.
    let (code, anchored) = s.run(
        "set",
        json!({"path":WIDGETS,
        "select":{"kind":"id","id":"ParentA1"},"guard":parent["revision"],
        "part":"title","content":"Loser"}),
        &[],
    );
    assert_eq!(code, 2, "{anchored}");
    assert_eq!(
        anchored["error"]["current_writer"],
        expected_writer(&s, &head),
        "{anchored}"
    );
    assert_eq!(read(&s.root, WIDGETS), c2);
    assert_eq!(s.head(), head);
}

#[test]
fn move_refusals_attribute_native_and_typed_source_guards_without_adding_a_path() {
    use super::move_fixture::{A, ID, MoveStore};
    for typed in [false, true] {
        let s = MoveStore::new("tight", false);
        let mut stale = s.request();
        let won = s.ok(
            "set",
            json!({"path":A,"select":{"kind":"id","id":ID},
            "guard":stale["guard"],"content":"[x] **Changed.** Winning source writer."}),
        );
        if typed {
            stale["guard"] = json!(item_guard(&s.root, A, ID));
        }
        let lost = s.refuses(stale, "guard_conflict", None);
        assert!(lost["error"].get("path").is_none(), "{lost}");
        assert_eq!(
            lost["error"]["current_writer"]["commit"], won["commit"]["sha"],
            "{lost}"
        );
        assert_eq!(
            lost["error"]["current_writer"]["author"],
            "Synthetic Tester <tester@example.invalid>"
        );
        assert!(lost["error"]["current_writer"]["time"].is_i64());
    }
}

#[test]
fn archive_refusals_attribute_the_source_or_destination_guard_to_its_own_file() {
    for source in [false, true] {
        let s = archive_store(&format!("conflict-archive-{source}"));
        let id = s.items()[0].clone();
        let (code, done) = s.set(&id, "[x] **Task.** Ready to archive.", &[]);
        assert_eq!(code, 0, "{done}");
        let stale = archive_request(&s, &id);
        let (code, won) = if source {
            s.set(&id, "[x] **Task.** New source revision.", &[])
        } else {
            s.run(
                "append",
                json!({"path":stale["path"],"select":stale["select"],
                "guard":stale["destination_guard"],"content":"Unrelated destination paragraph.\n"}),
                &[],
            )
        };
        assert_eq!(code, 0, "{won}");
        let before = (
            read(&s.root, WIDGETS),
            read(&s.root, "archive/month/closed.md"),
            s.head(),
            s.receipts(),
        );
        let (code, lost) = s.run("archive-copy", stale, &[]);
        assert_eq!(code, 2, "{lost}");
        assert_eq!(lost["error"]["code"], "guard_conflict");
        assert!(lost["error"].get("path").is_none(), "{lost}");
        assert_eq!(
            lost["error"]["current_writer"],
            expected_writer(&s, won["commit"]["sha"].as_str().unwrap()),
            "{lost}"
        );
        assert_eq!(
            (
                read(&s.root, WIDGETS),
                read(&s.root, "archive/month/closed.md"),
                s.head(),
                s.receipts()
            ),
            before
        );
    }
}

#[test]
fn frontmatter_key_conflicts_attribute_the_winning_revision_only_in_commit_mode() {
    for enabled in [false, true] {
        let s = Store::new(&format!("conflict-key-{enabled}"), "refuse");
        if !enabled {
            s.configure(json!({"commit":"off"}));
        }
        let original =
            "---\nstate: before\nother: untouched\n---\n\n# Synthetic\n\nUntouched paragraph.\n";
        std::fs::write(s.root.join(WIDGETS), original).unwrap();
        s.git(&["add", "-A"]);
        s.git(&["commit", "-qm", "Synthetic frontmatter key fixture"]);
        let select = json!({"kind":"frontmatter_key","key":"state"});
        let (code, old) = s.run("get", json!({"path":WIDGETS,"select":select}), &[]);
        assert_eq!(code, 0, "{old}");
        let stale = yaml_set("state", "after", old["revision"].as_str().unwrap(), false);
        let (code, won) = s.run("write", stale.clone(), &[]);
        assert_eq!(code, 0, "{won}");
        if enabled {
            assert_eq!(won["commit"]["status"], "committed", "{won}");
        } else {
            // Keep readable committed history in off mode too: absence must
            // follow commit policy, rather than an uncommitted target.
            s.git(&["add", WIDGETS]);
            s.git(&["commit", "-qm", "Record synthetic key update"]);
        }
        let head = s.head();
        let before = read(&s.root, WIDGETS);
        let receipts = s.receipts();
        let (code, current) = s.run("get", json!({"path":WIDGETS,"select":select}), &[]);
        assert_eq!(code, 0, "{current}");
        let (code, lost) = s.run("write", stale, &[]);
        assert_eq!(code, 2, "{lost}");
        assert_eq!(lost["error"]["code"], "guard_conflict");
        assert_eq!(lost["error"]["current"], current["revision"]);
        if enabled {
            assert_eq!(
                lost["error"]["current_writer"],
                expected_writer(&s, &head),
                "{lost}"
            );
        } else {
            assert!(lost["error"].get("current_writer").is_none(), "{lost}");
        }
        assert_eq!(read(&s.root, WIDGETS), before);
        assert_eq!(s.head(), head);
        assert_eq!(s.receipts(), receipts);
        assert_eq!(before, original.replace("state: before", "state: after"));
    }
}
