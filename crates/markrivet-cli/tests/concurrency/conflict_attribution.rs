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
            let loser = winner.clone();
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
