use super::*;
use markrivet_core::{Document, Selector, document::Target};

const ARCHIVE: &str = "archive/month/closed.md";

fn config(s: &Store, change: impl FnOnce(&mut Value)) {
    let path = s.root.join(".rivet/project.json");
    let mut value: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    change(&mut value);
    std::fs::write(path, value.to_string()).unwrap();
}

fn commit_fixture(s: &Store) {
    s.git(&["add", "-A"]);
    s.git(&["commit", "-qm", "synthetic section fixture"]);
}

fn source(s: &Store, text: &str) {
    source_stamped(s, text, &[json!({"kind":"document"})]);
}

/// Each selector is one `stamp`, guarded by the unit it names.
fn source_stamped(s: &Store, text: &str, selects: &[Value]) {
    s.configure(json!({"commit":"off"}));
    std::fs::write(s.root.join(WIDGETS), text).unwrap();
    for select in selects {
        let guard = if select["kind"] == "heading_path" {
            s.run("get", json!({"path":WIDGETS,"select":select}), &[]).1["revision"].clone()
        } else {
            s.run("map", json!({"path":WIDGETS}), &[]).1["revision"].clone()
        };
        let (code, out) = s.run(
            "stamp",
            json!({"path":WIDGETS,"guard":guard,"select":select}),
            &[],
        );
        assert_eq!(code, 0, "{out}");
    }
    s.configure(json!({"commit":"per-write","on_dirty":"refuse"}));
    commit_fixture(s);
}

/// The default stamp leaves history tasks without stays; `Detail` is stamped
/// whole, so its top-level list items, ticked tasks included, get their own.
fn source_with_ticked_tasks(s: &Store, text: &str) {
    source_stamped(
        s,
        text,
        &[
            json!({"kind":"collections"}),
            json!({"kind":"heading_path","path":["Detail"]}),
        ],
    );
}

pub(super) fn matrix_store(name: &str, section: bool) -> Store {
    let s = archive_store(name);
    if section {
        config(&s, |c| {
            c["collections"]["actions"]["archive"] = json!(["items/**/*.md"]);
            c["section_archives"] =
                json!({"history":{"files":["tracking/*.md"],"archive":["archive/**/*.md"]}});
        });
        source_with_ticked_tasks(
            &s,
            "# Synthetic\n\n## Action\n\n- [ ] **Keep.** A task.\n\n## Log\n\n### Earlier\n\nEarlier history.\n\n### Entry\n\nRefresh the fixtures.\n\n- [x] A ticked task\n  - [X] A nested ticked task\n\n#### Detail\n\n- [x] A stayed ticked task\n  - A nested plain item\n- A plain list\n\nNested prose.\n",
        );
    }
    s
}

fn section_id(s: &Store, title: &str) -> String {
    let doc = Document::parse(&read(&s.root, WIDGETS)).unwrap();
    let i = doc
        .sections
        .iter()
        .position(|sec| sec.path.last().is_some_and(|t| t == title))
        .unwrap();
    doc.section_ids(i)[0].clone()
}

pub(super) fn matrix_ids(s: &Store, section: bool) -> Vec<String> {
    if section {
        vec![section_id(s, "Earlier"), section_id(s, "Entry")]
    } else {
        s.items()
    }
}

pub(super) fn parent_stay(s: &Store, id: &str) -> Option<String> {
    let doc = Document::parse(&read(&s.root, WIDGETS)).unwrap();
    let target = doc.resolve(&Selector::Id { id: id.into() }).unwrap();
    match target {
        Target::Section(i) => doc.sections[i]
            .parent
            .map(|p| doc.section_ids(p)[0].clone()),
        _ => None,
    }
}

pub(super) fn add_parent(s: &Store, id: &str, request: &mut Value) {
    if let Some(parent) = parent_stay(s, id) {
        request["archive"]["parent"] = json!(parent);
    }
}

fn deletion(s: &Store, id: &str, copy: &Value) -> Value {
    let mut request = receipted_request(s, id);
    request["archive"] =
        json!({"path":ARCHIVE,"copy_op":copy["commit"]["copy_op"],"commit":copy["commit"]["sha"]});
    add_parent(s, id, &mut request);
    request
}

fn unchanged(s: &Store, command: &str, request: Value, reason: &str) -> Value {
    let before = (
        read(&s.root, WIDGETS),
        read(&s.root, ARCHIVE),
        s.head(),
        std::fs::read(s.root.join(".git/index")).unwrap(),
        s.records(),
    );
    let (code, out) = s.run(command, request, &[]);
    assert_eq!(code, 2, "{reason}: {out}");
    assert!(out.to_string().contains(reason), "expected {reason}: {out}");
    assert_eq!(read(&s.root, WIDGETS), before.0);
    assert_eq!(read(&s.root, ARCHIVE), before.1);
    assert_eq!(s.head(), before.2);
    assert_eq!(std::fs::read(s.root.join(".git/index")).unwrap(), before.3);
    assert_eq!(s.records(), before.4);
    out
}

fn attachments(doc: &Document, ids: &[String]) -> Vec<&'static str> {
    ids.iter()
        .map(
            |id| match doc.resolve(&Selector::Id { id: id.clone() }).unwrap() {
                Target::Section(_) => "section",
                Target::Item { .. } => "item",
                Target::Block(_) => "block",
                _ => "other",
            },
        )
        .collect()
}

#[test]
fn identity_content_and_attachments_match_the_native_delete() {
    let s = matrix_store("section-identity", true);
    source(
        &s,
        "# Synthetic\n\n## Log\n\n### Entry {#Entry001}\n\nStayed prose. <!-- stay:Para0001 -->\n\n- A plain list\n  - A nested plain item\n\n#### Detail\n\nNested prose.\n\n```\n<!-- stay:Code0001 -->\n```\n",
    );
    let id = section_id(&s, "Entry");
    let source = read(&s.root, WIDGETS);
    let doc = Document::parse(&source).unwrap();
    let (code, preview) = s.run(
        "delete",
        {
            let mut r = receipted_request(&s, &id);
            r["preview"] = json!(true);
            r
        },
        &[],
    );
    assert_eq!(code, 0, "{preview}");
    let (code, copy) = s.run("archive-copy", archive_request(&s, &id), &[]);
    assert_eq!(code, 0, "{copy}");
    let ids: Vec<String> =
        serde_json::from_value(copy["commit"]["archive_copy"]["copy"]["ids"].clone()).unwrap();
    let dropped = preview["ops"][0]["dropped"].clone();
    assert_eq!(json!(ids), dropped, "{preview}");
    let archive = Document::parse(&read(&s.root, ARCHIVE)).unwrap();
    assert_eq!(attachments(&doc, &ids), attachments(&archive, &ids));
    assert!(ids.len() >= 4, "{ids:?}");
    assert_eq!(read(&s.root, WIDGETS), source);
    let (code, deleted) = s.run("delete", deletion(&s, &id, &copy), &[]);
    assert_eq!(code, 0, "{deleted}");
    let events = s.events(deleted["commit"]["op"].as_str().unwrap());
    let receipt = &events[0]["delete_receipt"];
    let mut canonical_ids = ids.clone();
    canonical_ids.sort();
    assert_eq!(
        receipt["operation"]["dropped"],
        json!(canonical_ids),
        "{deleted}"
    );
    let (code, verified) = s.run(
        "verify-delete",
        json!({"parent":source,"candidate":read(&s.root,WIDGETS),"receipt":receipt}),
        &[],
    );
    assert_eq!(code, 0, "{verified}");
}

#[test]
fn consumed_heading_prefix_archive_copy_keeps_exact_bytes() {
    for nl in ["\n", "\r\n"] {
        let s = matrix_store("section-definition-prefix", true);
        source(
            &s,
            &"# Synthetic\n\n[r]: /synthetic\nB\n---\n\nSee [r].\n".replace('\n', nl),
        );
        s.configure(json!({"commit":"off"}));
        std::fs::write(
            s.root.join(ARCHIVE),
            "# Archive\n\nKeep.\n".replace('\n', nl),
        )
        .unwrap();
        stamp(&s.root, ARCHIVE);
        s.configure(json!({"commit":"per-write","on_dirty":"refuse"}));
        commit_fixture(&s);
        let original = read(&s.root, WIDGETS);
        let archive_before = read(&s.root, ARCHIVE);
        let doc = Document::parse(&original).unwrap();
        let id = section_id(&s, "B");
        let target = doc.resolve(&Selector::Id { id: id.clone() }).unwrap();
        let Target::Section(section) = target else {
            panic!("section")
        };
        let text = doc.sections[section].whole.slice(&original).unwrap();
        assert!(text.starts_with("[r]: /synthetic"));
        let select = json!({"kind":"heading_path","path":["Archive"]});
        let (code, destination) = s.run("get", json!({"path":ARCHIVE,"select":select}), &[]);
        assert_eq!(code, 0, "{destination}");
        let parent = doc.section_ids(doc.sections[section].parent.unwrap())[0].clone();
        let (code, copy) = s.run("archive-copy", json!({"source":WIDGETS,"id":id,"guard":doc.target_revision(target),"parent":parent,"path":ARCHIVE,"select":select,"destination_guard":destination["revision"]}), &[]);
        assert_eq!(code, 0, "{copy}");
        assert_eq!(read(&s.root, WIDGETS), original);
        let archived = read(&s.root, ARCHIVE);
        assert!(archived.starts_with(&archive_before));
        assert!(archived.contains(text.trim_end_matches(['\r', '\n'])));
        let after = Document::parse(&archived).unwrap();
        let copied = after.resolve(&Selector::Id { id }).unwrap();
        assert_eq!(after.target_revision(copied), doc.target_revision(target));
        let ids: Vec<String> =
            serde_json::from_value(copy["commit"]["archive_copy"]["copy"]["ids"].clone()).unwrap();
        assert_eq!(attachments(&doc, &ids), attachments(&after, &ids));
    }
}

#[test]
fn definition_run_at_a_section_boundary_archives_with_fresh_evidence() {
    for nl in ["\n", "\r\n"] {
        for indent in ["", " ", "   "] {
            let s = matrix_store("section-definition-boundary", true);
            let original = format!("# Synthetic\n<!-- stay:root0001 -->\n\n## A\n<!-- stay:entry001 -->\n\nText.\n\n[r]: /u\n<!-- stay:run hash=sha256:6976f06631a5 -->\n{indent}[s]: /v\nB\n---\n<!-- stay:peer0001 -->\n\nBody.\n").replace('\n', nl);
            let archive_before =
                "# Archive\n<!-- stay:archroot -->\n\n## Closed\n<!-- stay:closed01 -->\n\nKeep.\n"
                    .replace('\n', nl);
            std::fs::write(s.root.join(WIDGETS), &original).unwrap();
            std::fs::write(s.root.join(ARCHIVE), &archive_before).unwrap();
            commit_fixture(&s);
            let doc = Document::parse(&original).unwrap();
            let Target::Block(run) = doc.resolve(&Selector::Id { id: "run".into() }).unwrap()
            else {
                panic!("run")
            };
            assert!(doc.block_hash(run).starts_with("6976f06631a5"));
            let select = json!({"kind":"heading_path","path":["Archive"]});
            let (code, destination) = s.run("get", json!({"path":ARCHIVE,"select":select}), &[]);
            assert_eq!(code, 0, "{destination}");
            let mut request = archive_request(&s, "entry001");
            request["select"] = select;
            request["destination_guard"] = destination["revision"].clone();
            let (code, copy) = s.run("archive-copy", request.clone(), &[]);
            assert_eq!(code, 0, "{copy}");
            assert_eq!(read(&s.root, WIDGETS), original);
            let start = original.find("## A").unwrap();
            let end = original.find(&format!("{indent}[s]:")).unwrap();
            let archived = read(&s.root, ARCHIVE);
            assert_eq!(
                archived,
                format!("{archive_before}{nl}{}", &original[start..end])
            );
            let after = Document::parse(&archived).unwrap();
            assert_eq!(
                attachments(&doc, &["entry001".into(), "run".into()]),
                attachments(&after, &["entry001".into(), "run".into()])
            );
            let Target::Block(copied_run) =
                after.resolve(&Selector::Id { id: "run".into() }).unwrap()
            else {
                panic!("run")
            };
            assert_eq!(after.block_hash(copied_run), doc.block_hash(run));
            let (code, retry) = s.run("archive-copy", request, &[]);
            assert_eq!(code, 0, "{retry}");
            assert_eq!(retry["status"], "unchanged");
            assert_eq!(read(&s.root, ARCHIVE), archived);
            let (code, deleted) = s.run("delete", deletion(&s, "entry001", &copy), &[]);
            assert_eq!(code, 0, "{deleted}");
            assert_eq!(
                read(&s.root, WIDGETS),
                format!("{}{}", &original[..start], &original[end..])
            );
            assert_eq!(read(&s.root, ARCHIVE), archived);
        }
    }
}

const BODY_TEXT: &str = "Body.\n";
const REFERENCE_DEFINITION: &str = "[reference]: /synthetic\n";
const REFERENCE_WITH_MULTILINE_TITLE: &str = "[reference]: /synthetic\n  \"multiline title\"\n";
const FENCED_CODE: &str = "```\ncode\n```\n";
const NO_BREAK_SPACE_LINE: &str = "Body.\n\u{a0}\n";

/// Archive, retry and delete one section with this ending, recovering the delete
/// from a crash: three blank counts, with and without a section after the
/// destination, each in its own store. One test per ending and line ending lets
/// the cases run in parallel.
fn separators_and_recovery_keep_provenance(ending: &str, nl: &str) {
    for blanks in [0, 1, 3] {
        for sibling in [false, true] {
            let s = matrix_store("section-separators", true);
            let text = format!(
                "# Synthetic\n\n## Log\n\n### A\n\n{ending}{}### B\n\nSecond.\n",
                " \n\t\n".repeat(blanks)
            );
            source(&s, &text.replace('\n', nl));
            // Exercise EOF and an existing following equal-level destination.
            s.configure(json!({"commit":"off"}));
            std::fs::write(
                s.root.join(ARCHIVE),
                format!(
                    "# Archive\n\n## Closed\n{}",
                    if sibling {
                        "\n## Following\n\nKeep.\n"
                    } else {
                        ""
                    }
                )
                .replace('\n', nl),
            )
            .unwrap();
            stamp(&s.root, ARCHIVE);
            s.configure(json!({"commit":"per-write","on_dirty":"refuse"}));
            commit_fixture(&s);
            let a = section_id(&s, "A");
            let b = section_id(&s, "B");
            let request = archive_request(&s, &a);
            let original = read(&s.root, WIDGETS);
            let (code, copy) = s.run("archive-copy", request.clone(), &[]);
            assert_eq!(code, 0, "{nl:?} {blanks} {sibling} {ending:?}: {copy}");
            let (code, appended) = s.run("archive-copy", archive_request(&s, &b), &[]);
            assert_eq!(code, 0, "{appended}");
            let (code, retry) = s.run("archive-copy", request, &[]);
            assert_eq!(code, 0, "{retry}");
            assert_eq!(retry["status"], "unchanged");
            assert_eq!(retry["commit"]["sha"], copy["commit"]["sha"]);
            let archive = read(&s.root, ARCHIVE);
            assert!(archive.contains(&ending.replace('\n', nl)));
            let delete = deletion(&s, &a, &copy);
            s.kill_at("after_rename", "delete", &delete, &[]);
            let candidate = read(&s.root, WIDGETS);
            let op = s.record()["op"].as_str().unwrap().to_string();
            let recovered = s.recover(json!({}), &[]);
            assert_eq!(one_result(&recovered)["result"], "committed", "{recovered}");
            assert_eq!(read(&s.root, ARCHIVE), archive);
            assert_eq!(read(&s.root, WIDGETS), candidate);
            assert!(s.records().is_empty());
            let events = s.events(&op);
            let receipt = &events[0]["delete_receipt"];
            let (code, verified) = s.run(
                "verify-delete",
                json!({"parent":original,"candidate":candidate,"receipt":receipt}),
                &[],
            );
            assert_eq!(code, 0, "{recovered}: {verified}");
        }
    }
}

#[test]
fn separators_and_recovery_keep_provenance_after_body_text_lf() {
    separators_and_recovery_keep_provenance(BODY_TEXT, "\n");
}

#[test]
fn separators_and_recovery_keep_provenance_after_body_text_crlf() {
    separators_and_recovery_keep_provenance(BODY_TEXT, "\r\n");
}

#[test]
fn separators_and_recovery_keep_provenance_after_reference_definition_lf() {
    separators_and_recovery_keep_provenance(REFERENCE_DEFINITION, "\n");
}

#[test]
fn separators_and_recovery_keep_provenance_after_reference_definition_crlf() {
    separators_and_recovery_keep_provenance(REFERENCE_DEFINITION, "\r\n");
}

#[test]
fn separators_and_recovery_keep_provenance_after_reference_with_multiline_title_lf() {
    separators_and_recovery_keep_provenance(REFERENCE_WITH_MULTILINE_TITLE, "\n");
}

#[test]
fn separators_and_recovery_keep_provenance_after_reference_with_multiline_title_crlf() {
    separators_and_recovery_keep_provenance(REFERENCE_WITH_MULTILINE_TITLE, "\r\n");
}

#[test]
fn separators_and_recovery_keep_provenance_after_fenced_code_lf() {
    separators_and_recovery_keep_provenance(FENCED_CODE, "\n");
}

#[test]
fn separators_and_recovery_keep_provenance_after_fenced_code_crlf() {
    separators_and_recovery_keep_provenance(FENCED_CODE, "\r\n");
}

#[test]
fn separators_and_recovery_keep_provenance_after_no_break_space_line_lf() {
    separators_and_recovery_keep_provenance(NO_BREAK_SPACE_LINE, "\n");
}

#[test]
fn separators_and_recovery_keep_provenance_after_no_break_space_line_crlf() {
    separators_and_recovery_keep_provenance(NO_BREAK_SPACE_LINE, "\r\n");
}

/// A copy that lands at end of file ends with the source unit's own trailing
/// blank lines, so the archived unit reads with the frozen source guard. A copy
/// before a following section keeps the single separator newline.
#[test]
fn eof_copy_reads_with_the_frozen_source_guard_and_mid_file_bytes_are_unchanged() {
    for nl in ["\n", "\r\n"] {
        for tail in ["", "\n", " \n\t\n\n"] {
            for source_last in [true, false] {
                for sibling in [false, true] {
                    let case = format!("{nl:?} {tail:?} last={source_last} sibling={sibling}");
                    let s = matrix_store("section-eof-revision", true);
                    let text = if source_last {
                        format!(
                            "# Synthetic\n\n## Log\n\n### B\n\nSecond.\n\n### A\n\nBody.\n{tail}"
                        )
                    } else {
                        format!("# Synthetic\n\n## Log\n\n### A\n\nBody.\n{tail}### B\n\nSecond.\n")
                    };
                    source(&s, &text.replace('\n', nl));
                    s.configure(json!({"commit":"off"}));
                    std::fs::write(
                        s.root.join(ARCHIVE),
                        format!(
                            "# Archive\n\n## Closed\n{}",
                            if sibling {
                                "\n## Following\n\nKeep.\n"
                            } else {
                                ""
                            }
                        )
                        .replace('\n', nl),
                    )
                    .unwrap();
                    stamp(&s.root, ARCHIVE);
                    s.configure(json!({"commit":"per-write","on_dirty":"refuse"}));
                    commit_fixture(&s);
                    let a = section_id(&s, "A");
                    let request = archive_request(&s, &a);
                    let source_doc = Document::parse(&read(&s.root, WIDGETS)).unwrap();
                    let Target::Section(i) =
                        source_doc.resolve(&Selector::Id { id: a.clone() }).unwrap()
                    else {
                        panic!("{case}: A is a section");
                    };
                    let whole = source_doc.sections[i]
                        .whole
                        .slice(&source_doc.source)
                        .unwrap();
                    // Every tail line is unowned blank, so the content extent excludes it.
                    let content = whole.strip_suffix(&tail.replace('\n', nl)).unwrap();
                    assert!(content.ends_with(&format!("Body.{nl}")), "{case}");
                    let before = read(&s.root, ARCHIVE);
                    let (code, copy) = s.run("archive-copy", request.clone(), &[]);
                    assert_eq!(code, 0, "{case}: {copy}");
                    assert_eq!(copy["commit"]["status"], "committed", "{case}: {copy}");
                    let after = read(&s.root, ARCHIVE);
                    if sibling {
                        // The pre-fix shape: blank line, content, one separator newline.
                        let at = before.find("## Following").unwrap();
                        let mut expected = before[..at].to_string();
                        if !expected.ends_with('\n') {
                            expected.push_str(nl);
                        }
                        if !expected.ends_with(&format!("{nl}{nl}")) {
                            expected.push_str(nl);
                        }
                        expected.push_str(content);
                        expected.push_str(nl);
                        expected.push_str(&before[at..]);
                        assert_eq!(after, expected, "{case}");
                    } else {
                        assert!(after.ends_with(whole), "{case}: {after:?}");
                        assert_eq!(
                            item_guard(&s.root, ARCHIVE, &a),
                            request["guard"].as_str().unwrap(),
                            "{case}: archived unit revision differs from its frozen guard"
                        );
                    }
                    let (code, retry) = s.run("archive-copy", request, &[]);
                    assert_eq!(code, 0, "{case}: {retry}");
                    assert_eq!(retry["status"], "unchanged", "{case}");
                    let (code, deleted) = s.run("delete", deletion(&s, &a, &copy), &[]);
                    assert_eq!(code, 0, "{case}: {deleted}");
                    assert_eq!(read(&s.root, ARCHIVE), after, "{case}");
                }
            }
        }
    }
}

#[test]
fn item_copy_to_end_of_file_reads_with_the_frozen_source_guard() {
    let s = archive_store("item-eof-revision");
    let ids = s.items();
    // The fixture's Closed section ends the archive file.
    let request = archive_request(&s, &ids[1]);
    let (code, copy) = s.run("archive-copy", request.clone(), &[]);
    assert_eq!(code, 0, "{copy}");
    assert_eq!(
        item_guard(&s.root, ARCHIVE, &ids[1]),
        request["guard"].as_str().unwrap()
    );
}

#[test]
fn terminal_owned_content_and_consumed_indentation_refuse_without_publication() {
    for nl in ["\n", "\r\n"] {
        for ending in [
            "body",
            "- <?\n ",
            "```\ncontent\n\n",
            "```\ncontent\n \n",
            "```\ncontent\n\t\n",
            "<pre>\ncontent\n\n",
            "<pre>\ncontent\n \n",
            "<pre>\ncontent\n\t\n",
        ] {
            let s = matrix_store("section-owned-eof", true);
            source(
                &s,
                &format!("# Synthetic\n\n## Log\n\n### Entry\n\n{ending}").replace('\n', nl),
            );
            let request = archive_request(&s, &section_id(&s, "Entry"));
            unchanged(
                &s,
                "archive-copy",
                request,
                if ending.ends_with('\n') {
                    "parser-owned"
                } else {
                    "terminated final physical line"
                },
            );
        }
    }
}

#[test]
fn placement_and_parent_preconditions_are_explicit() {
    let s = matrix_store("section-placement", true);
    let id = section_id(&s, "Entry");
    let mut request = archive_request(&s, &id);
    let parent = request["parent"].clone();
    request.as_object_mut().unwrap().remove("parent");
    unchanged(&s, "archive-copy", request.clone(), "requires a parent");
    request["parent"] = json!(id);
    unchanged(&s, "archive-copy", request.clone(), "direct parent");
    request["parent"] = parent;
    // Existing descendants close when the correctly leveled incoming heading arrives.
    s.configure(json!({"commit":"off"}));
    std::fs::write(
        s.root.join(ARCHIVE),
        "# Archive\n\n## Closed\n\n### Existing\n\n#### Deep\n\nKeep.\n",
    )
    .unwrap();
    stamp(&s.root, ARCHIVE);
    s.configure(json!({"commit":"per-write","on_dirty":"refuse"}));
    commit_fixture(&s);
    let (code, out) = s.run("archive-copy", archive_request(&s, &id), &[]);
    assert_eq!(code, 0, "{out}");
    let doc = Document::parse(&read(&s.root, ARCHIVE)).unwrap();
    let Target::Section(i) = doc.resolve(&Selector::Id { id }).unwrap() else {
        panic!()
    };
    assert_eq!(
        doc.sections[doc.sections[i].parent.unwrap()]
            .path
            .last()
            .unwrap(),
        "Closed"
    );
    for heading in ["##", "####"] {
        let s = matrix_store("section-level", true);
        source(
            &s,
            &format!("# Synthetic\n\n## Log\n\n{heading} Entry\n\nBody.\n"),
        );
        let request = archive_request(&s, &section_id(&s, "Entry"));
        unchanged(&s, "archive-copy", request, "one heading level");
    }
    let s = matrix_store("section-legacy-parent", true);
    let doc = Document::parse(&read(&s.root, WIDGETS)).unwrap();
    let p = doc
        .sections
        .iter()
        .position(|s| s.path.last().unwrap() == "Log")
        .unwrap();
    let mut text = doc.source.clone();
    text.replace_range(
        doc.sections[p].heading.start..doc.sections[p].heading.end,
        "## Log {#parent01}",
    );
    std::fs::write(s.root.join(WIDGETS), text).unwrap();
    commit_fixture(&s);
    let request = archive_request(&s, &section_id(&s, "Entry"));
    unchanged(&s, "archive-copy", request, "stamped direct parent");
}

#[test]
fn eligibility_refusals_leave_every_write_surface_identical() {
    for variant in [
        "unaddressed",
        "duplicate-outside",
        "legacy-child",
        "drift",
        "title",
        "unstamped",
        "destination-id",
        "other-copy",
        "item-parent",
        "item-delete-parent",
        "protected-heading",
        "protected-excluded",
    ] {
        let s = matrix_store("section-eligibility", true);
        let mut id = section_id(&s, "Entry");
        let mut request = archive_request(&s, &id);
        let reason = match variant {
            "unaddressed" => {
                source(
                    &s,
                    "# Synthetic\n\n## Log\n\n### Entry\n\n- outer\n  - inner <!-- stay:Loose001 subhash=sha256:111111111111 -->\n",
                );
                id = section_id(&s, "Entry");
                request = archive_request(&s, &id);
                "unaddressed stay Loose001"
            }
            "duplicate-outside" => {
                let text = format!(
                    "{}\n## Outside\n\n- outer\n  - inner <!-- stay:{id} subhash=sha256:111111111111 -->\n",
                    read(&s.root, WIDGETS)
                );
                std::fs::write(s.root.join(WIDGETS), text).unwrap();
                commit_fixture(&s);
                let doc = Document::parse(&read(&s.root, WIDGETS)).unwrap();
                let entry = doc
                    .sections
                    .iter()
                    .position(|s| s.path.last().unwrap() == "Entry")
                    .unwrap();
                request["guard"] = json!(doc.target_revision(Target::Section(entry)));
                "not unique"
            }
            "legacy-child" => {
                let doc = Document::parse(&read(&s.root, WIDGETS)).unwrap();
                let child = doc
                    .sections
                    .iter()
                    .find(|s| s.path.last().unwrap() == "Detail")
                    .unwrap();
                let mut text = doc.source.clone();
                text.replace_range(
                    child.heading.start..child.heading.end,
                    "#### Detail {#Legacy01}",
                );
                std::fs::write(s.root.join(WIDGETS), text).unwrap();
                commit_fixture(&s);
                request = archive_request(&s, &id);
                "legacy-only heading stay Legacy01"
            }
            "drift" => {
                let text = read(&s.root, WIDGETS).replace("Nested prose.", "Changed nested prose.");
                // Give a nested paragraph its own stale addressed marker.
                let text = text.replace(
                    "Changed nested prose.",
                    "Changed nested prose. <!-- stay:Drift001 hash=sha256:111111111111 -->",
                );
                std::fs::write(s.root.join(WIDGETS), text).unwrap();
                commit_fixture(&s);
                request = archive_request(&s, &id);
                "Drift001 evidence has drifted"
            }
            "title" => {
                id = section_id(&s, "Synthetic");
                request = archive_request(&s, &id);
                "level-1 title"
            }
            "unstamped" => {
                let doc = Document::parse(&read(&s.root, WIDGETS)).unwrap();
                let entry = doc
                    .sections
                    .iter()
                    .find(|s| s.path.last().unwrap() == "Entry")
                    .unwrap();
                let mut text = doc.source.clone();
                text.replace_range(
                    entry.heading.start..entry.heading.end,
                    "### Entry {#Entry001}",
                );
                std::fs::write(s.root.join(WIDGETS), text).unwrap();
                commit_fixture(&s);
                request = archive_request(&s, "Entry001");
                "own heading stay"
            }
            "destination-id" => {
                let text = format!(
                    "{}\n### Existing\n<!-- stay:{id} -->\n\nBody.\n",
                    read(&s.root, ARCHIVE)
                );
                std::fs::write(s.root.join(ARCHIVE), text).unwrap();
                commit_fixture(&s);
                "marker ownership differ"
            }
            "other-copy" => {
                let other = section_id(&s, "Earlier");
                let (code, copy) = s.run("archive-copy", archive_request(&s, &other), &[]);
                assert_eq!(code, 0, "{copy}");
                let request = deletion(&s, &id, &copy);
                unchanged(&s, "delete", request, "provenance does not describe");
                continue;
            }
            "item-parent" | "item-delete-parent" => {
                let s = archive_store("item-parent-refusal");
                let id = &s.items()[1];
                let mut request = archive_request(&s, id);
                if variant == "item-parent" {
                    request["parent"] = json!("Parent01");
                    unchanged(&s, "archive-copy", request, "only valid for a section");
                } else {
                    let (code, copy) = s.run("archive-copy", request, &[]);
                    assert_eq!(code, 0, "{copy}");
                    let mut request = deletion(&s, id, &copy);
                    request["archive"]["parent"] = json!("Parent01");
                    unchanged(&s, "delete", request, "only valid for a section");
                }
                continue;
            }
            "protected-heading" | "protected-excluded" => {
                config(&s, |c| {
                    c["collections"]["actions"]["subsections"] = json!(true);
                    c["collections"]["actions"]["exclude"] = json!(["Plans"]);
                });
                source(
                    &s,
                    "# Synthetic\n\n## Action\n\n### Plans\n\nPlain excluded content.\n\n## Log\n\nKeep.\n",
                );
                id = section_id(
                    &s,
                    if variant == "protected-heading" {
                        "Action"
                    } else {
                        "Plans"
                    },
                );
                request = archive_request(&s, &id);
                "protected subtree"
            }
            _ => unreachable!(),
        };
        unchanged(&s, "archive-copy", request, reason);
    }
}

/// A synthetic store whose one open action waits on `Checked1`, a ticked box
/// with its own stay in the Log entry `Entry`.
fn waiting_store(name: &str, mark: &str) -> Store {
    let s = matrix_store(name, true);
    let schema_path = s.root.join(".rivet/schemas/tracker-action.json");
    let mut schema: Value =
        serde_json::from_str(&std::fs::read_to_string(&schema_path).unwrap()).unwrap();
    schema["fields"]["waits"] = json!({"type":"string","from":"label","label":"Waits"});
    std::fs::write(schema_path, schema.to_string()).unwrap();
    source_stamped(
        &s,
        &format!(
            "# Synthetic\n\n## Action\n\n- [ ] **Waiter.**\n  **Waits**: item:Checked1\n- [ ] **Other.** No wait label.\n\n## Log\n\n### Entry\n\n- [x] No stay.\n- [{mark}] **Finished.** <!-- stay:Checked1 subhash=sha256:111111111111 -->\n\n### Kept\n\nAfter it.\n"
        ),
        &[json!({"kind":"collections"})],
    );
    refresh_item(&s, "Checked1");
    s
}

/// The wait on `Checked1` reads ready from `path`, and the citation resolves.
fn waiter_is_ready(s: &Store, path: &str, at: &str) {
    let (code, out) = s.run(
        "query",
        json!({"collection":"actions","ready":{"field":"waits"}}),
        &[],
    );
    assert_eq!(code, 0, "{at}: {out}");
    assert_eq!(out["readiness"]["ready"], 1, "{at}: {out}");
    assert_eq!(out["diagnostics"], json!([]), "{at}: {out}");
    let on = &out["items"][0]["wait"]["on"];
    assert_eq!(on["id"], "Checked1", "{at}: {out}");
    assert_eq!(on["path"], path, "{at}: {out}");
    assert_eq!(on["done"], true, "{at}: {out}");
    assert_eq!(on["archived"], path == ARCHIVE, "{at}: {out}");
    let (code, out) = s.run("doctor", json!({}), &[]);
    assert_eq!(code, 0, "{at}: {out}");
    assert!(!out.to_string().contains("Checked1"), "{at}: {out}");
}

#[test]
fn a_wait_on_a_stayed_ticked_task_reads_ready_at_every_step_of_its_archive() {
    for (mark, crash) in [
        ("x", None),
        ("X", None),
        ("x", Some("before_rename")),
        ("x", Some("after_rename")),
        ("x", Some("committed")),
    ] {
        let s = waiting_store("section-readiness", mark);
        waiter_is_ready(&s, WIDGETS, "before");
        let id = section_id(&s, "Entry");
        let original = read(&s.root, WIDGETS);
        let request = archive_request(&s, &id);
        if let Some(point) = crash {
            s.kill_at(point, "archive-copy", &request, &[]);
            waiter_is_ready(&s, WIDGETS, &format!("copy killed at {point}"));
            s.recover(json!({}), &[]);
            waiter_is_ready(&s, WIDGETS, &format!("copy recovered from {point}"));
        } else {
            // Another process reads while the copy is written but not committed.
            let pause = Pause::new(&s.root, "after_rename");
            let child = pause.wait_for(s.spawn("archive-copy", &request, &[pause.env()]));
            waiter_is_ready(&s, WIDGETS, "during the copy");
            pause.release();
            let (code, out) = finish(child);
            assert_eq!(code, 0, "{out}");
        }
        // Replays the committed copy, or makes the one the crash prevented.
        let (code, copy) = s.run("archive-copy", request, &[]);
        assert_eq!(code, 0, "{copy}");
        assert_eq!(read(&s.root, WIDGETS), original);
        let archive = read(&s.root, ARCHIVE);
        waiter_is_ready(&s, WIDGETS, "in both files");

        let delete = deletion(&s, &id, &copy);
        if let Some(point) = crash {
            s.kill_at(point, "delete", &delete, &[]);
            let gone = read(&s.root, WIDGETS) != original;
            let carrier = if gone { ARCHIVE } else { WIDGETS };
            waiter_is_ready(&s, carrier, &format!("delete killed at {point}"));
            s.recover(json!({}), &[]);
            waiter_is_ready(&s, carrier, &format!("delete recovered from {point}"));
            if !gone {
                let (code, out) = s.run("delete", delete, &[]);
                assert_eq!(code, 0, "{out}");
            }
        } else {
            let pause = Pause::new(&s.root, "after_rename");
            let child = pause.wait_for(s.spawn("delete", &delete, &[pause.env()]));
            waiter_is_ready(&s, ARCHIVE, "during the delete");
            pause.release();
            let (code, out) = finish(child);
            assert_eq!(code, 0, "{out}");
            assert!(out["dangling_citations"].is_null(), "{out}");
        }
        waiter_is_ready(&s, ARCHIVE, "archived");
        assert!(!read(&s.root, WIDGETS).contains("stay:Checked1"));
        assert_eq!(read(&s.root, ARCHIVE), archive);
        assert!(s.records().is_empty());
    }
}

/// A definition outside the section decides whether `[x]![ref]` is a checkbox.
/// The bytes copy the same either way, so the task state is compared too.
#[test]
fn a_copy_whose_tasks_would_read_differently_in_the_archive_refuses() {
    const DEFINITION: &str = "[ref]: /synthetic\n\n";
    const STAYED: &str = "- [x]![ref] Done. <!-- stay:Checked1 subhash=sha256:111111111111 -->";
    for (body, in_source, in_archive, refusal) in [
        (STAYED, true, false, Some("task state")),
        (STAYED, false, true, Some("task state")),
        ("- [x]![ref] Done.", true, false, Some("task state")),
        ("- [x]![ref] Done.", false, true, Some("task state")),
        ("> - [x]![ref] Done.", true, false, Some("task state")),
        ("> - [x]![ref] Done.", false, true, Some("task state")),
        (
            "- Outer\n  - [x]![ref] Done.",
            true,
            false,
            Some("task state"),
        ),
        (
            "- Outer\n  - [x]![ref] Done.",
            false,
            true,
            Some("task state"),
        ),
        ("- [ ]![ref] Text here.", false, true, Some("unticked task")),
        (STAYED, true, true, None),
        ("- [x]![ref] Done.", true, true, None),
        ("> - [x]![ref] Done.", true, true, None),
        ("- Outer\n  - [x]![ref] Done.", true, true, None),
    ] {
        let s = matrix_store("section-task-context", true);
        let definition = |on: bool| if on { DEFINITION } else { "" };
        source_stamped(
            &s,
            &format!(
                "# Synthetic\n\n{}## Log\n\n### Entry\n\n{body}\n",
                definition(in_source)
            ),
            &[json!({"kind":"collections"})],
        );
        if body == STAYED {
            refresh_item(&s, "Checked1");
        }
        s.configure(json!({"commit":"off"}));
        std::fs::write(
            s.root.join(ARCHIVE),
            format!("# Archive\n\n{}## Closed\n", definition(in_archive)),
        )
        .unwrap();
        stamp(&s.root, ARCHIVE);
        s.configure(json!({"commit":"per-write","on_dirty":"refuse"}));
        commit_fixture(&s);
        let id = section_id(&s, "Entry");
        let request = archive_request(&s, &id);
        if let Some(reason) = refusal {
            unchanged(&s, "archive-copy", request, reason);
            continue;
        }
        let source_before = read(&s.root, WIDGETS);
        let archive_before = read(&s.root, ARCHIVE);
        let source_doc = Document::parse(&source_before).unwrap();
        let (code, copy) = s.run("archive-copy", request.clone(), &[]);
        assert_eq!(code, 0, "{copy}");
        assert_eq!(read(&s.root, WIDGETS), source_before);
        let archive_after = read(&s.root, ARCHIVE);
        assert!(archive_after.starts_with(&archive_before));
        let archive_doc = Document::parse(&archive_after).unwrap();
        let ids = if body == STAYED {
            vec![id.clone(), "Checked1".into()]
        } else {
            vec![id.clone()]
        };
        assert_eq!(
            attachments(&source_doc, &ids),
            attachments(&archive_doc, &ids)
        );
        // The definition leaves the archive afterwards: the source stays.
        let text = read(&s.root, ARCHIVE).replace(DEFINITION, "");
        std::fs::write(s.root.join(ARCHIVE), text).unwrap();
        commit_fixture(&s);
        unchanged(&s, "archive-copy", request, "task state");
        unchanged(&s, "delete", deletion(&s, &id, &copy), "task state");
    }
}

/// Two collection items under `## Action`, `body` first, with the reference
/// definitions each file carries outside every item.
fn item_store(name: &str, body: &str, in_source: &str, in_archive: &str) -> Store {
    let s = archive_store(name);
    source_stamped(
        &s,
        &format!(
            "# Synthetic\n\n{in_source}## Action\n\n{body}\n\n- [x] **Plain.** Unaffected.\n  - [x] A nested box\n"
        ),
        &[json!({"kind":"collections"})],
    );
    s.configure(json!({"commit":"off"}));
    std::fs::write(
        s.root.join(ARCHIVE),
        format!("# Archive\n\n{in_archive}## Closed\n"),
    )
    .unwrap();
    stamp(&s.root, ARCHIVE);
    s.configure(json!({"commit":"per-write","on_dirty":"refuse"}));
    commit_fixture(&s);
    s
}

/// The stay of the item of `item_store` holding `title`. `query` lists valid
/// members only, and a box followed by an image leaves the title unread.
fn stay_of(s: &Store, title: &str) -> String {
    let doc = Document::parse(&read(&s.root, WIDGETS)).unwrap();
    doc.lists
        .iter()
        .flat_map(|l| &l.items)
        .find(|it| it.span.slice(&doc.source).unwrap().contains(title))
        .map(|it| doc.stay_ids(&it.markers)[0].clone())
        .unwrap()
}

const REF: &str = "[ref]: /synthetic\n\n";
const OWN_BOX: &str = "- [x]![ref] **Widget.** Done.";
const NESTED_BOX: &str = "- [x] **Widget.** Done.\n  - [x]![ref] Nested.";

/// A definition outside the item decides whether `[x]![ref]`, or `[x]` itself,
/// is a checkbox, so an item copy compares every box the parser reads in it.
#[test]
fn an_item_copy_whose_boxes_would_read_differently_in_the_archive_refuses() {
    const BOX_LABEL: &str = "[x]: /synthetic\n\n";
    const NESTED_OPEN: &str = "- [x] **Widget.** Done.\n  - Plain\n    - [ ]![ref] Nested.";
    const QUOTED: &str = "- [x] **Widget.** Done.\n\n  > - [x]![ref] Quoted.";
    for (body, in_source, in_archive) in [
        (OWN_BOX, REF, ""),
        ("- [x] **Widget.** Done.", "", BOX_LABEL),
        (NESTED_BOX, REF, ""),
        (NESTED_BOX, "", REF),
        (NESTED_OPEN, REF, ""),
        (NESTED_OPEN, "", REF),
        (QUOTED, REF, ""),
        (QUOTED, "", REF),
    ] {
        let s = item_store("item-task-context", body, in_source, in_archive);
        unchanged(
            &s,
            "archive-copy",
            archive_request(&s, &stay_of(&s, "**Widget.**")),
            "task state",
        );
        // The sibling's boxes read the same in both files, unless `[x]` is a link.
        if in_archive == BOX_LABEL {
            continue;
        }
        let plain = stay_of(&s, "**Plain.**");
        let (code, copy) = s.run("archive-copy", archive_request(&s, &plain), &[]);
        assert_eq!(code, 0, "{body:?}: {copy}");
        let (code, out) = s.run("delete", deletion(&s, &plain, &copy), &[]);
        assert_eq!(code, 0, "{body:?}: {out}");
    }
}

/// The definition leaves the archive after the copy: the source item stays.
#[test]
fn an_item_retry_and_delete_compare_boxes_with_the_current_archive() {
    for body in [OWN_BOX, NESTED_BOX] {
        let s = item_store("item-task-retry", body, REF, REF);
        let id = stay_of(&s, "**Widget.**");
        let request = archive_request(&s, &id);
        let (code, copy) = s.run("archive-copy", request.clone(), &[]);
        assert_eq!(code, 0, "{copy}");
        let (code, retry) = s.run("archive-copy", request.clone(), &[]);
        assert_eq!(code, 0, "{retry}");
        assert_eq!(retry["status"], "unchanged", "{retry}");
        let text = read(&s.root, ARCHIVE).replace(REF, "");
        std::fs::write(s.root.join(ARCHIVE), text).unwrap();
        commit_fixture(&s);
        unchanged(&s, "archive-copy", request, "task state");
        unchanged(&s, "delete", deletion(&s, &id, &copy), "task state");
    }
}

/// Recovery repeats the comparison: a definition that leaves the `edited` file
/// between the crash and the recovery keeps the write uncommitted.
fn recovery_refuses(command: &str, body: &str, edited: &str, reason: &str) {
    let s = item_store("item-task-recovery", body, REF, REF);
    let id = stay_of(&s, "**Widget.**");
    let mut request = archive_request(&s, &id);
    if command == "delete" {
        let (code, copy) = s.run("archive-copy", request, &[]);
        assert_eq!(code, 0, "{copy}");
        request = deletion(&s, &id, &copy);
    }
    s.kill_at("after_rename", command, &request, &[]);
    let text = read(&s.root, edited).replace(REF, "");
    std::fs::write(s.root.join(edited), text).unwrap();
    s.git(&["commit", "-qm", "outside definition edit", "--", edited]);
    let before = (read(&s.root, WIDGETS), read(&s.root, ARCHIVE), s.head());
    let out = s.recover(json!({}), &[]);
    let result = one_result(&out);
    assert_eq!(result["result"], "repair_required", "{out}");
    assert_eq!(result["reason"], reason, "{out}");
    assert!(
        result["detail"].as_str().unwrap().contains("task state"),
        "{out}"
    );
    assert_eq!(
        (read(&s.root, WIDGETS), read(&s.root, ARCHIVE), s.head()),
        before
    );
}

/// An own box that stops being one leaves its collection, which refuses first.
#[test]
fn item_copy_recovery_compares_boxes_with_the_current_source() {
    recovery_refuses(
        "archive-copy",
        NESTED_BOX,
        WIDGETS,
        "archive_source_changed",
    );
}

#[test]
fn item_delete_recovery_compares_boxes_with_the_current_archive() {
    for body in [OWN_BOX, NESTED_BOX] {
        recovery_refuses("delete", body, ARCHIVE, "delete_receipt_rebind");
    }
}

/// A prune policy reads its bundle, not the project, so the bundle carries
/// what a wait resolves from: the section archive, committed and unchanged.
#[test]
fn a_prune_snapshot_captures_section_archives_and_binds_their_bytes() {
    let s = waiting_store("section-snapshot", "x");
    let notes = "notes/CLOSED.md";
    config(&s, |c| {
        c["section_archives"]["history"]["files"] = json!(["tracking/*.md", "notes/*.md"]);
    });
    std::fs::create_dir_all(s.root.join("notes")).unwrap();
    std::fs::write(s.root.join(notes), "# Notes\n").unwrap();
    commit_fixture(&s);
    let id = section_id(&s, "Entry");
    let (code, copy) = s.run("archive-copy", archive_request(&s, &id), &[]);
    assert_eq!(code, 0, "{copy}");
    let (code, out) = s.run("prune-snapshot", json!({}), &[]);
    assert_eq!(code, 0, "{out}");
    let snapshot: markrivet_core::prune_snapshot::Snapshot =
        serde_json::from_value(out["snapshot"].clone()).unwrap();
    snapshot.verify().unwrap();
    assert_eq!(snapshot.inputs[ARCHIVE], read(&s.root, ARCHIVE));
    assert_eq!(snapshot.inputs[notes], "# Notes\n");
    // A version-2 reader recomputes both lists from the collections' globs.
    assert_eq!(snapshot.archives, Vec::<String>::new());
    assert!(snapshot.live.contains(&WIDGETS.into()));
    assert!(!snapshot.live.contains(&notes.into()));

    // The bundle alone answers the wait once the source section is gone.
    let (code, out) = s.run("delete", deletion(&s, &id, &copy), &[]);
    assert_eq!(code, 0, "{out}");
    let (code, out) = s.run("prune-snapshot", json!({}), &[]);
    assert_eq!(code, 0, "{out}");
    let scratch = s.root.join("../section-snapshot-scratch");
    let _ = std::fs::remove_dir_all(&scratch);
    for (path, text) in out["snapshot"]["inputs"].as_object().unwrap() {
        let target = scratch.join(path);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(target, text.as_str().unwrap()).unwrap();
    }
    let (code, read_back) = rivet(
        &scratch,
        "query",
        json!({"collection":"actions","ready":{"field":"waits"}}),
    );
    assert_eq!(code, 0, "{read_back}");
    assert_eq!(
        read_back["items"][0]["wait"]["on"]["path"], ARCHIVE,
        "{read_back}"
    );
    std::fs::remove_dir_all(&scratch).unwrap();

    // A source `ready` cannot read refuses capture; a hidden one is in neither.
    std::fs::write(s.root.join("notes/.hidden.md"), "# Hidden\n").unwrap();
    let (code, hidden) = s.run("prune-snapshot", json!({}), &[]);
    assert_eq!(code, 0, "{hidden}");
    assert_eq!(hidden["snapshot"]["revision"], out["snapshot"]["revision"]);
    let link = s.root.join("notes/LINK.md");
    std::os::unix::fs::symlink(s.root.join(notes), &link).unwrap();
    let (code, refused) = s.run("prune-snapshot", json!({}), &[]);
    assert_eq!(code, 2, "{refused}");
    assert_eq!(refused["error"]["path"], "notes/LINK.md", "{refused}");
    std::fs::remove_file(&link).unwrap();

    // A changed section archive invalidates the guard; a dirty one refuses.
    let mut request = receipted_request(&s, &s.items()[0]);
    request["policy_guard"] = out["snapshot"]["revision"].clone();
    let text = read(&s.root, ARCHIVE);
    std::fs::write(s.root.join(ARCHIVE), format!("{text}\nLater.\n")).unwrap();
    let source = read(&s.root, WIDGETS);
    for (command, request) in [("prune-snapshot", json!({})), ("delete", request)] {
        let (code, out) = s.run(command, request, &[]);
        assert_eq!(code, 2, "{out}");
        assert_eq!(out["error"]["code"], "policy_conflict", "{out}");
        assert_eq!(out["error"]["path"], ARCHIVE, "{out}");
    }
    assert_eq!(read(&s.root, WIDGETS), source);
}

/// Replace a synthetic item digest with the item's real one.
fn refresh_item(s: &Store, id: &str) {
    let doc = Document::parse(&read(&s.root, WIDGETS)).unwrap();
    let i = doc
        .markers
        .iter()
        .position(|m| m.lexical.id.as_deref() == Some(id))
        .unwrap();
    let (fresh, _) = doc.marker_evidence(i).unwrap();
    let text = doc.source.replace("111111111111", &fresh[..12]);
    std::fs::write(s.root.join(WIDGETS), text).unwrap();
    commit_fixture(s);
}

#[test]
fn an_unticked_task_or_nested_stay_anywhere_refuses_the_whole_section() {
    for (body, reason) in [
        ("- [ ] Open.", "unticked task-list item"),
        ("- [x] Done.\n- [ ] Open.", "unticked task-list item"),
        (
            "- [x] Done.\n  - [ ] Nested open.",
            "unticked task-list item",
        ),
        ("- Plain.\n  1. [ ] Nested open.", "unticked task-list item"),
        ("> - [ ] Quoted open.", "unticked task-list item"),
        // Only a definition outside the section makes these checkboxes.
        ("- [x] Done.\n- [ ]![ref] Open.", "unticked task-list item"),
        (
            "- [x] Done.\n\n#### Child\n\n> 1. [x] Done.\n>    - [ ]![ref] Open.",
            "unticked task-list item",
        ),
        (
            "- [x] Stayed. <!-- stay:Checked1 subhash=sha256:111111111111 -->\n- [ ]![ref] Open.",
            "unticked task-list item",
        ),
        (
            "- [x] Done.\n\n#### Child\n\n* [ ] Open in a child.",
            "unticked task-list item",
        ),
        (
            "- [x] Stayed. <!-- stay:Checked1 subhash=sha256:111111111111 -->\n  - [ ] Open under it.",
            "unticked task-list item",
        ),
        (
            "- [x] Done.\n  - [x] Stayed. <!-- stay:Checked1 subhash=sha256:111111111111 -->",
            "unaddressed stay Checked1",
        ),
    ] {
        let s = matrix_store("section-task-refusal", true);
        source_stamped(
            &s,
            &format!("# Synthetic\n\n[ref]: /synthetic\n\n## Log\n\n### Entry\n\n{body}\n"),
            &[json!({"kind":"collections"})],
        );
        if body.starts_with("- [x] Stayed.") {
            refresh_item(&s, "Checked1");
        }
        let request = archive_request(&s, &section_id(&s, "Entry"));
        unchanged(&s, "archive-copy", request, reason);
    }
}

/// `[x]`, `[X]`, nested, ordered and quoted tasks, with and without their own
/// stay, beside every kind of stay a section can carry. `[-]` is text to the
/// parser.
#[test]
fn a_ticked_section_archives_replays_deletes_and_comes_back_exactly() {
    for nl in ["\n", "\r\n"] {
        for crash in [false, true] {
            let s = matrix_store("section-ticked", true);
            source_with_ticked_tasks(
                &s,
                &"# Synthetic\n\n## Action\n\n- [ ] **Keep.** A task.\n\n## Log\n\n### Before\n\n- [ ] Open work next door.\n\n### Entry\n\nStayed prose. <!-- stay:Para0001 -->\n\n- [x] Done.\n  - [X] Nested done.\n- [X] Also done.\n- [-] Dropped.\n<!-- stay:List0001 -->\n\n1. [x] Ordered.\n\n> - [x] Quoted.\n\n#### Detail\n\n- [x] Stayed and done.\n  - [x] Nested under it.\n- A second item\n\n1) [X] Stayed and ordered.\n\n### After\n\n- [ ] Open work after it.\n"
                    .replace('\n', nl),
            );
            s.configure(json!({"commit":"off"}));
            std::fs::write(
                s.root.join(ARCHIVE),
                "# Archive\n\n## Closed\n\n### Older\n\nKept.\n\n## Following\n\nKeep.\n"
                    .replace('\n', nl),
            )
            .unwrap();
            stamp(&s.root, ARCHIVE);
            s.configure(json!({"commit":"per-write","on_dirty":"refuse"}));
            commit_fixture(&s);

            let id = section_id(&s, "Entry");
            let original = read(&s.root, WIDGETS);
            let envelope = read(&s.root, ARCHIVE);
            let doc = Document::parse(&original).unwrap();
            let Target::Section(i) = doc.resolve(&Selector::Id { id: id.clone() }).unwrap() else {
                panic!("Entry is a section");
            };
            let whole = doc.sections[i].whole;
            let content = original[whole.start..whole.end].trim_end();
            let request = archive_request(&s, &id);

            if crash {
                s.kill_at("after_rename", "archive-copy", &request, &[]);
                let out = s.recover(json!({}), &[]);
                assert_eq!(one_result(&out)["result"], "committed", "{out}");
            } else {
                let (code, out) = s.run("archive-copy", request.clone(), &[]);
                assert_eq!(code, 0, "{out}");
                assert_eq!(out["commit"]["status"], "committed", "{out}");
            }
            assert_eq!(read(&s.root, WIDGETS), original);
            let archive = read(&s.root, ARCHIVE);
            // Only the copy was inserted, at the end of `Closed`.
            let at = envelope.find("## Following").unwrap();
            let inserted = archive
                .strip_prefix(&envelope[..at])
                .and_then(|rest| rest.strip_suffix(&envelope[at..]))
                .unwrap();
            assert_eq!(inserted.trim(), content, "{archive}");

            // Every stay arrived once, on the same kind of unit, still verifying.
            let copied = Document::parse(&archive).unwrap();
            let ids: Vec<String> = doc
                .markers
                .iter()
                .filter(|m| whole.contains(m.lexical.span.start))
                .map(|m| m.lexical.id.clone().unwrap())
                .collect();
            let kinds = attachments(&doc, &ids);
            for kind in ["section", "item", "block"] {
                assert!(kinds.contains(&kind), "{kinds:?}");
            }
            assert_eq!(attachments(&copied, &ids), kinds);
            let stayed_ticks = |doc: &Document| {
                ids.iter()
                    .filter(|id| {
                        matches!(doc.resolve(&Selector::Id { id: (*id).clone() }),
                            Ok(Target::Item { list, item })
                                if doc.lists[list].items[item].checkbox.as_ref().is_some_and(|c| c.checked))
                    })
                    .count()
            };
            assert_eq!((stayed_ticks(&doc), stayed_ticks(&copied)), (2, 2));
            for id in &ids {
                let marks: Vec<_> = (0..copied.markers.len())
                    .filter(|m| copied.markers[*m].lexical.id.as_ref() == Some(id))
                    .collect();
                assert_eq!(marks.len(), 1, "{id}");
                if let Some((fresh, Some(stored))) = copied.marker_evidence(marks[0]) {
                    assert!(fresh.starts_with(&stored), "{id}");
                }
            }

            // A replayed copy answers with the committed one.
            let (code, copy) = s.run("archive-copy", request.clone(), &[]);
            assert_eq!(code, 0, "{copy}");
            assert_eq!(copy["status"], "unchanged", "{copy}");
            assert_eq!(read(&s.root, ARCHIVE), archive);

            let delete = deletion(&s, &id, &copy);
            let op = if crash {
                s.kill_at("after_rename", "delete", &delete, &[]);
                let op = s.record()["op"].as_str().unwrap().to_string();
                let out = s.recover(json!({}), &[]);
                assert_eq!(one_result(&out)["result"], "committed", "{out}");
                op
            } else {
                let (code, out) = s.run("delete", delete, &[]);
                assert_eq!(code, 0, "{out}");
                out["commit"]["op"].as_str().unwrap().to_string()
            };
            let removed = format!("{}{}", &original[..whole.start], &original[whole.end..]);
            assert_eq!(read(&s.root, WIDGETS), removed);
            assert_eq!(read(&s.root, ARCHIVE), archive);
            let receipt = &s.events(&op)[0]["delete_receipt"];
            let (code, verified) = s.run(
                "verify-delete",
                json!({"parent":original,"candidate":removed,"receipt":receipt}),
                &[],
            );
            assert_eq!(code, 0, "{verified}");

            // Git brings the section back; its committed copy still proves it.
            s.git(&["revert", "--no-edit", "HEAD"]);
            assert_eq!(read(&s.root, WIDGETS), original);
            let (code, again) = s.run("archive-copy", request, &[]);
            assert_eq!(code, 0, "{again}");
            assert_eq!(again["status"], "unchanged", "{again}");
            assert_eq!(again["commit"]["sha"], copy["commit"]["sha"]);
            let (code, out) = s.run("delete", deletion(&s, &id, &again), &[]);
            assert_eq!(code, 0, "{out}");
            assert_eq!(read(&s.root, WIDGETS), removed);
            assert_eq!(read(&s.root, ARCHIVE), archive);
        }
    }
}

#[test]
fn shared_section_namespaces_work_without_collections_and_keep_live_precedence() {
    let s = matrix_store("section-only", true);
    config(&s, |c| {
        c["collections"] = json!({});
    });
    commit_fixture(&s);
    let (code, out) = s.run("archive-mkdir", json!({"path":"archive/new-month"}), &[]);
    assert_eq!(code, 0, "{out}");
    assert!(s.root.join("archive/new-month").is_dir());
    let id = section_id(&s, "Entry");
    let (code, copy) = s.run("archive-copy", archive_request(&s, &id), &[]);
    assert_eq!(code, 0, "{copy}");
    let project = markrivet_core::fs::Project::open(&s.root).unwrap();
    let config = markrivet_core::schema::load_config(&project).unwrap();
    let (files, _, errors) =
        markrivet_core::citations::scope(&project, &config, &Default::default());
    assert!(errors.is_empty(), "{errors:?}");
    assert!(files.contains(&(WIDGETS.into(), false)));
    assert!(files.contains(&(ARCHIVE.into(), true)));
    let mut carriers = markrivet_core::citations::IdMap::default();
    for (path, archived) in files {
        carriers.add(
            &path,
            &Document::parse(&project.read(&path).unwrap()).unwrap(),
            archived,
        );
    }
    let citation_doc = Document::parse(&format!("See section:{id}.\n")).unwrap();
    let citation = markrivet_core::citations::citations(&citation_doc)
        .pop()
        .unwrap();
    assert!(carriers.check(&citation).is_none());
    let (code, out) = s.run("delete", deletion(&s, &id, &copy), &[]);
    assert_eq!(code, 0, "{out}");
    let mut carriers = markrivet_core::citations::IdMap::default();
    for (path, archived) in
        markrivet_core::citations::scope(&project, &config, &Default::default()).0
    {
        carriers.add(
            &path,
            &Document::parse(&project.read(&path).unwrap()).unwrap(),
            archived,
        );
    }
    assert!(carriers.check(&citation).is_none());
}

#[test]
fn section_archive_glob_overlap_refuses_before_any_file_exists() {
    for (live, history, item_archive) in [
        ("tracking/*.md", "tracking/HISTORY_*.md", "items/*.md"),
        ("tracking/**/LOG_?.md", "**/LOG_a.md", "items/*.md"),
        (
            "tracking/*.md",
            "archive/*/history.md",
            "archive/**/h?story.md",
        ),
    ] {
        let root = scratch("section-glob-overlap");
        std::fs::create_dir(root.join(".rivet")).unwrap();
        std::fs::write(root.join(".rivet/project.json"),json!({"collections":{"tasks":{"schema":"not-loaded@1","files":[live],"section":"Action","archive":[item_archive]}},"section_archives":{"history":{"files":["other/*.md"],"archive":[history]}}}).to_string()).unwrap();
        let project = markrivet_core::fs::Project::open(&root).unwrap();
        let error = markrivet_core::schema::load_config(&project).unwrap_err();
        assert!(error.message.contains("overlaps"), "{error:?}");
    }
    let root = scratch("section-other-source-overlap");
    std::fs::create_dir(root.join(".rivet")).unwrap();
    std::fs::write(root.join(".rivet/project.json"),json!({"section_archives":{"one":{"files":["one/*.md"],"archive":["two/*.md"]},"two":{"files":["two/*.md"],"archive":["archive/two/*.md"]}}}).to_string()).unwrap();
    let project = markrivet_core::fs::Project::open(&root).unwrap();
    assert!(
        markrivet_core::schema::load_config(&project)
            .unwrap_err()
            .message
            .contains("overlaps")
    );
}

#[test]
fn section_duplicate_search_covers_other_history_and_collection_archives() {
    for other in ["items/month/other.md", "history/month/other.md"] {
        let s = matrix_store("section-global-duplicate", true);
        config(&s, |c| {
            c["section_archives"]["other"] =
                json!({"files":["other/*.md"],"archive":["history/**/*.md"]});
        });
        let id = section_id(&s, "Entry");
        std::fs::create_dir_all(s.root.join(other).parent().unwrap()).unwrap();
        std::fs::write(
            s.root.join(other),
            format!("# Other\n\n### Entry\n<!-- stay:{id} -->\n\nCopy.\n"),
        )
        .unwrap();
        // A live citation does not excuse a second archive carrier.
        let text = format!(
            "{}\n## Citation\n\nSee section:{id}.\n",
            read(&s.root, WIDGETS)
        );
        std::fs::write(s.root.join(WIDGETS), text).unwrap();
        commit_fixture(&s);
        let request = archive_request(&s, &id);
        unchanged(
            &s,
            "archive-copy",
            request,
            "another archive already carries",
        );
    }
}

#[test]
fn item_copy_and_retry_ignore_unrelated_conflicting_or_unreadable_archives() {
    for bad in ["conflicting", "symlink"] {
        let s = archive_store("item-unrelated-archive");
        config(&s, |c| {
            c["section_archives"] =
                json!({"history":{"files":["tracking/*.md"],"archive":["history/**/*.md"]}});
        });
        let id = &s.items()[1];
        std::fs::create_dir_all(s.root.join("history/month")).unwrap();
        if bad == "symlink" {
            std::os::unix::fs::symlink("missing", s.root.join("history/month/history.md")).unwrap();
        } else {
            std::fs::write(
                s.root.join("history/month/history.md"),
                format!(
                    "# Other\n\n- [x] conflicting <!-- stay:{id} subhash=sha256:111111111111 -->\n"
                ),
            )
            .unwrap();
        }
        // The collection's broad archive namespace must be narrowed away from history.
        config(&s, |c| {
            c["collections"]["actions"]["archive"] = json!(["archive/**/*.md"]);
        });
        commit_fixture(&s);
        let request = archive_request(&s, id);
        let (code, copy) = s.run("archive-copy", request.clone(), &[]);
        assert_eq!(code, 0, "{copy}");
        let (code, retry) = s.run("archive-copy", request, &[]);
        assert_eq!(code, 0, "{retry}");
        assert_eq!(retry["status"], "unchanged");
    }
}

#[test]
fn ancestry_is_rechecked_under_the_writer_lock_for_copy_delete_and_retry() {
    for command in ["archive-copy", "delete"] {
        let s = matrix_store("section-ancestry-race", true);
        // A skipped source level lets a native insert become the existing entry's
        // new direct parent while leaving all entry bytes and its revision intact.
        source(&s, "# Synthetic\n\n## Log\n\n#### Entry\n\nBody.\n");
        s.configure(json!({"commit":"off"}));
        std::fs::write(
            s.root.join(ARCHIVE),
            "# Archive\n\n## Container\n\n### Closed\n",
        )
        .unwrap();
        stamp(&s.root, ARCHIVE);
        s.configure(json!({"commit":"per-write","on_dirty":"refuse"}));
        commit_fixture(&s);
        let id = section_id(&s, "Entry");
        let mut copy_request = archive_request(&s, &id);
        copy_request["select"] = json!({"kind":"heading_path","path":["Container","Closed"]});
        let (_, dest) = s.run(
            "get",
            json!({"path":ARCHIVE,"select":copy_request["select"]}),
            &[],
        );
        copy_request["destination_guard"] = dest["revision"].clone();
        let request = if command == "delete" {
            let (code, copy) = s.run("archive-copy", copy_request.clone(), &[]);
            assert_eq!(code, 0, "{copy}");
            deletion(&s, &id, &copy)
        } else {
            copy_request.clone()
        };
        let parent = section_id(&s, "Log");
        let insert = json!({"path":WIDGETS,"select":{"kind":"id","id":parent},"guard":item_guard(&s.root,WIDGETS,&parent),"position":"start","content":"### New parent\n","stamp":true});
        let pause = Pause::new(&s.root, "before_rename");
        let published = Pause {
            dir: pause.dir.clone(),
            point: "after_rename",
        };
        let both = (
            "RIVET_TEST_PAUSE",
            format!("before_rename,after_rename:{}", pause.dir.display()),
        );
        let mover = s.spawn("insert", &insert, &[both]);
        pause.wait();
        let waiting = s.spawn(command, &request, &[]);
        wait_for_writer_lock(&s.root, &waiting);
        pause.release();
        published.wait();
        let moved = read(&s.root, WIDGETS);
        assert_eq!(
            item_guard(&s.root, WIDGETS, &id),
            request["guard"].as_str().unwrap()
        );
        published.release();
        let (code, out) = finish(mover);
        assert_eq!(code, 0, "{out}");
        let archive = read(&s.root, ARCHIVE);
        let head = s.head();
        let index = std::fs::read(s.root.join(".git/index")).unwrap();
        let (code, out) = finish(waiting);
        assert_eq!(code, 2, "{out}");
        assert!(out.to_string().contains("direct parent"), "{out}");
        assert_eq!(read(&s.root, WIDGETS), moved);
        assert_eq!(read(&s.root, ARCHIVE), archive);
        assert_eq!(s.head(), head);
        assert_eq!(std::fs::read(s.root.join(".git/index")).unwrap(), index);
        assert!(s.records().is_empty());
        unchanged(&s, command, request, "direct parent");
        // A wrapper resume of the frozen copy also retains the original parent.
        unchanged(&s, "archive-copy", copy_request, "direct parent");
    }
}

#[test]
fn corrupted_nested_archived_stay_requires_repair_and_keeps_the_delete_candidate() {
    let s = matrix_store("section-corrupt-recovery", true);
    let id = section_id(&s, "Entry");
    let (code, copy) = s.run("archive-copy", archive_request(&s, &id), &[]);
    assert_eq!(code, 0, "{copy}");
    let request = deletion(&s, &id, &copy);
    s.kill_at("after_rename", "delete", &request, &[]);
    let candidate = read(&s.root, WIDGETS);
    let archive = read(&s.root, ARCHIVE).replace("Nested prose.", "Corrupted nested prose.");
    std::fs::write(s.root.join(ARCHIVE), &archive).unwrap();
    s.git(&[
        "commit",
        "-qm",
        "synthetic nested archive corruption",
        "--",
        ARCHIVE,
    ]);
    let head = s.head();
    let index = std::fs::read(s.root.join(".git/index")).unwrap();
    let recovered = s.recover(json!({}), &[]);
    assert_eq!(
        one_result(&recovered)["result"],
        "repair_required",
        "{recovered}"
    );
    assert_eq!(read(&s.root, WIDGETS), candidate);
    assert_eq!(read(&s.root, ARCHIVE), archive);
    assert_eq!(s.head(), head);
    assert_eq!(std::fs::read(s.root.join(".git/index")).unwrap(), index);
    assert_eq!(s.records().len(), 1);
}

#[test]
fn pending_copy_retains_parent_for_every_recovery_source_check() {
    for mutation in ["missing-parent", "wrong-parent"] {
        let s = matrix_store("section-pending-parent", true);
        let id = section_id(&s, "Entry");
        let request = archive_request(&s, &id);
        let original = read(&s.root, WIDGETS);
        s.kill_at("after_rename", "archive-copy", &request, &[]);
        let mut record = s.record();
        assert_eq!(record["archive_parent"], request["parent"]);
        let path = s.root.join(format!(
            ".rivet/pending/{}.json",
            record["op"].as_str().unwrap()
        ));
        if mutation == "missing-parent" {
            record.as_object_mut().unwrap().remove("archive_parent");
        } else {
            record["archive_parent"] = json!(id);
        }
        std::fs::write(path, record.to_string()).unwrap();
        let archive = read(&s.root, ARCHIVE);
        let head = s.head();
        let index = std::fs::read(s.root.join(".git/index")).unwrap();
        let recovered = s.recover(json!({}), &[]);
        assert_eq!(
            one_result(&recovered)["result"],
            "repair_required",
            "{recovered}"
        );
        assert_eq!(read(&s.root, WIDGETS), original);
        assert_eq!(read(&s.root, ARCHIVE), archive);
        assert_eq!(s.head(), head);
        assert_eq!(std::fs::read(s.root.join(".git/index")).unwrap(), index);
        assert_eq!(s.records().len(), 1);
    }
}

#[test]
fn doctor_reports_a_history_namespace_walk_gap_for_live_citations() {
    let s = matrix_store("section-citation-gap", true);
    let id = section_id(&s, "Entry");
    let text = read(&s.root, WIDGETS).replace("A task.", &format!("See section:{id}."));
    std::fs::write(s.root.join(WIDGETS), text).unwrap();
    commit_fixture(&s);
    let project = markrivet_core::fs::Project::open(&s.root).unwrap();
    let faults = markrivet_core::fs::WalkFaults {
        directories: ["archive/month".into()].into(),
        ..Default::default()
    };
    let out = markrivet_core::doctor::run_with(&project, None, None, false, &faults).body;
    assert!(
        out["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["code"] == "citation_scope" && d["path"] == "archive/month"),
        "{out}"
    );
}

#[test]
fn reference_context_cannot_move_a_copied_stay_to_another_paragraph() {
    let s = matrix_store("section-reference-owner", true);
    source(
        &s,
        "# Synthetic\n\n[ref]: /synthetic\n\n## Log\n\n### Entry\n\nFirst [foo][ref](<!-- stay:Nested01 -->)\n\nSecond [bar][other](<!-- stay:Nested01 -->)\n",
    );
    let doc = Document::parse(&read(&s.root, WIDGETS)).unwrap();
    let Target::Block(block) = doc
        .resolve(&Selector::Id {
            id: "Nested01".into(),
        })
        .unwrap()
    else {
        panic!()
    };
    assert!(
        doc.blocks[block]
            .span
            .slice(&doc.source)
            .unwrap()
            .starts_with("First")
    );
    s.configure(json!({"commit":"off"}));
    std::fs::write(
        s.root.join(ARCHIVE),
        "# Archive\n\n[other]: /synthetic\n\n## Closed\n",
    )
    .unwrap();
    stamp(&s.root, ARCHIVE);
    s.configure(json!({"commit":"per-write","on_dirty":"refuse"}));
    commit_fixture(&s);
    let request = archive_request(&s, &section_id(&s, "Entry"));
    unchanged(&s, "archive-copy", request, "marker ownership differ");
}

#[test]
fn descendant_identity_ambiguity_refuses_retry_delete_and_delete_recovery() {
    for legacy_conflict in [true, false] {
        for operation in ["retry", "delete", "recovery"] {
            let s = matrix_store("section-descendant-ambiguity", true);
            let id = section_id(&s, "Entry");
            let request = archive_request(&s, &id);
            let (code, copy) = s.run("archive-copy", request.clone(), &[]);
            assert_eq!(code, 0, "{copy}");
            assert_eq!(copy["commit"]["status"], "committed", "{copy}");
            let ids: Vec<String> =
                serde_json::from_value(copy["commit"]["archive_copy"]["copy"]["ids"].clone())
                    .unwrap();
            let descendant = ids.iter().find(|v| **v != id).unwrap();
            let delete = deletion(&s, &id, &copy);
            if operation == "recovery" {
                s.kill_at("after_rename", "delete", &delete, &[]);
            }
            let candidate = read(&s.root, WIDGETS);
            let suffix = if legacy_conflict {
                format!(
                    "\n## Later {{#{descendant}}}\n<!-- stay:Foreign1 -->\n\nConflicting heading identity.\n"
                )
            } else {
                format!("\n## Later\n\nDuplicate <!-- stay:{descendant} -->\n")
            };
            let archive = format!("{}{suffix}", read(&s.root, ARCHIVE));
            std::fs::write(s.root.join(ARCHIVE), &archive).unwrap();
            s.git(&[
                "commit",
                "-qm",
                "synthetic descendant duplicate",
                "--",
                ARCHIVE,
            ]);
            if operation == "recovery" {
                let head = s.head();
                let index = std::fs::read(s.root.join(".git/index")).unwrap();
                let out = s.recover(json!({}), &[]);
                assert_eq!(one_result(&out)["result"], "repair_required", "{out}");
                assert!(
                    s.record()["repair"]["detail"]
                        .as_str()
                        .unwrap()
                        .contains("uniquely"),
                    "{}",
                    s.record()
                );
                assert_eq!(read(&s.root, WIDGETS), candidate);
                assert_eq!(read(&s.root, ARCHIVE), archive);
                assert_eq!(s.head(), head);
                assert_eq!(std::fs::read(s.root.join(".git/index")).unwrap(), index);
                assert_eq!(s.records().len(), 1);
            } else {
                unchanged(
                    &s,
                    if operation == "retry" {
                        "archive-copy"
                    } else {
                        "delete"
                    },
                    if operation == "retry" {
                        request
                    } else {
                        delete
                    },
                    "uniquely",
                );
            }
        }
    }
}

#[test]
fn source_rechecks_compare_marker_owners_with_the_frozen_copy_candidate() {
    for recovery in [false, true] {
        let s = matrix_store("section-source-context", true);
        source(
            &s,
            "# Synthetic\n\n[ref]: /synthetic\n\n## Log\n\n### Entry\n\nFirst [foo][ref](<!-- stay:Nested01 -->)\n\nSecond [bar][other](<!-- stay:Nested01 -->)\n",
        );
        s.configure(json!({"commit":"off"}));
        std::fs::write(
            s.root.join(ARCHIVE),
            "# Archive\n\n[ref]: /synthetic\n\n## Closed\n",
        )
        .unwrap();
        stamp(&s.root, ARCHIVE);
        s.configure(json!({"commit":"per-write","on_dirty":"refuse"}));
        commit_fixture(&s);
        let id = section_id(&s, "Entry");
        let request = archive_request(&s, &id);
        let archive = read(&s.root, ARCHIVE);
        let pause = Pause::new(&s.root, "planned");
        let child = if recovery {
            s.kill_at("after_rename", "archive-copy", &request, &[]);
            None
        } else {
            let c = s.spawn("archive-copy", &request, &[pause.env()]);
            pause.wait();
            Some(c)
        };
        // An editor ignoring Rivet's lock can change reference context outside
        // the guarded subtree and commit it while the copy waits.
        let changed = read(&s.root, WIDGETS).replace("[ref]: /synthetic", "[other]: /synthetic");
        std::fs::write(s.root.join(WIDGETS), &changed).unwrap();
        s.git(&[
            "commit",
            "-qm",
            "synthetic source reference context",
            "--",
            WIDGETS,
        ]);
        assert_eq!(item_guard(&s.root, WIDGETS, &id), request["guard"]);
        let head = s.head();
        let index = std::fs::read(s.root.join(".git/index")).unwrap();
        if let Some(child) = child {
            pause.release();
            let (code, out) = finish(child);
            assert_eq!(code, 2, "{out}");
            assert!(out.to_string().contains("marker ownership differ"), "{out}");
            assert_eq!(read(&s.root, ARCHIVE), archive);
            assert!(s.records().is_empty());
        } else {
            let archive = read(&s.root, ARCHIVE);
            let out = s.recover(json!({}), &[]);
            assert_eq!(one_result(&out)["result"], "repair_required", "{out}");
            assert_eq!(read(&s.root, ARCHIVE), archive);
            assert_eq!(s.records().len(), 1);
        }
        assert_eq!(read(&s.root, WIDGETS), changed);
        assert_eq!(s.head(), head);
        assert_eq!(std::fs::read(s.root.join(".git/index")).unwrap(), index);
    }
}

#[test]
fn retry_rechecks_both_marker_owners_against_verified_provenance() {
    for (change_source, change_archive) in
        [(true, true), (true, false), (false, true), (false, false)]
    {
        let s = matrix_store("section-retry-context", true);
        source(
            &s,
            "# Synthetic\n\n[ref]: /synthetic\n\n## Log\n\n### Entry\n\nFirst [foo][ref](<!-- stay:Nested01 -->)\n\nSecond [bar][other](<!-- stay:Nested01 -->)\n",
        );
        s.configure(json!({"commit":"off"}));
        std::fs::write(
            s.root.join(ARCHIVE),
            "# Archive\n\n[ref]: /synthetic\n\n## Closed\n",
        )
        .unwrap();
        stamp(&s.root, ARCHIVE);
        s.configure(json!({"commit":"per-write","on_dirty":"refuse"}));
        commit_fixture(&s);
        let id = section_id(&s, "Entry");
        let request = archive_request(&s, &id);
        let (code, copy) = s.run("archive-copy", request.clone(), &[]);
        assert_eq!(code, 0, "{copy}");
        assert_eq!(copy["commit"]["status"], "committed", "{copy}");
        let pause = Pause::new(&s.root, "archive_retry_checked");
        let child = s.spawn("archive-copy", &request, &[pause.env()]);
        let child = pause.wait_for(child);
        // An editor outside Rivet's lock can commit reference definitions that
        // switch a live stay's paragraph without touching the guarded subtree.
        for (path, changed) in [(WIDGETS, change_source), (ARCHIVE, change_archive)] {
            let before = read(&s.root, path);
            let after = if changed {
                before.replace("[ref]: /synthetic", "[other]: /synthetic")
            } else {
                before.replace(
                    "[ref]: /synthetic",
                    "[ref]: /synthetic\n[unused]: /synthetic",
                )
            };
            let old = Document::parse(&before).unwrap();
            let new = Document::parse(&after).unwrap();
            let select = Selector::Id { id: id.clone() };
            let old_target = old.resolve(&select).unwrap();
            let new_target = new.resolve(&select).unwrap();
            assert_eq!(
                old.target_revision(old_target),
                new.target_revision(new_target)
            );
            let stay = Selector::Id {
                id: "Nested01".into(),
            };
            let owner = new.target_span(new.resolve(&stay).unwrap()).0;
            assert!(owner.slice(&after).unwrap().starts_with(if changed {
                "Second"
            } else {
                "First"
            }));
            std::fs::write(s.root.join(path), after).unwrap();
        }
        s.git(&[
            "commit",
            "-qm",
            "synthetic retry reference context",
            "--",
            WIDGETS,
            ARCHIVE,
        ]);
        assert_eq!(item_guard(&s.root, WIDGETS, &id), request["guard"]);
        let source = read(&s.root, WIDGETS);
        let archive = read(&s.root, ARCHIVE);
        let head = s.head();
        let index = std::fs::read(s.root.join(".git/index")).unwrap();
        let records = s.records();
        pause.release();
        let (code, out) = finish(child);
        if change_source || change_archive {
            assert_eq!(
                code, 2,
                "source={change_source} archive={change_archive}: {out}"
            );
            assert!(out.to_string().contains("marker ownership differ"), "{out}");
        } else {
            assert_eq!(code, 0, "{out}");
            assert_eq!(out["status"], "unchanged");
            assert_eq!(out["commit"]["sha"], copy["commit"]["sha"]);
            assert_eq!(out["copy_op"], copy["commit"]["copy_op"]);
        }
        assert_eq!(read(&s.root, WIDGETS), source);
        assert_eq!(read(&s.root, ARCHIVE), archive);
        assert_eq!(s.head(), head);
        assert_eq!(std::fs::read(s.root.join(".git/index")).unwrap(), index);
        assert_eq!(s.records(), records);
    }
}

#[test]
fn item_archive_joins_the_last_list_before_top_level_definitions() {
    for nl in ["\n", "\r\n"] {
        let s = archive_store("item-before-definitions");
        let ids = s.items();
        let destination =
            "# Archive\n\n## Closed\n\n- Existing.\n<!-- stay:existing -->\n\n[r]: /synthetic\n"
                .replace('\n', nl);
        std::fs::write(s.root.join(ARCHIVE), &destination).unwrap();
        if nl == "\r\n" {
            std::fs::write(
                s.root.join(WIDGETS),
                read(&s.root, WIDGETS).replace('\n', nl),
            )
            .unwrap();
        }
        commit_fixture(&s);
        let source = read(&s.root, WIDGETS);
        let doc = Document::parse(&source).unwrap();
        let Target::Item { list, item } =
            doc.resolve(&Selector::Id { id: ids[1].clone() }).unwrap()
        else {
            panic!("item")
        };
        let payload = doc.lists[list].items[item]
            .span
            .slice(&source)
            .unwrap()
            .replace("\r\n", "\n")
            .replace('\n', nl);
        let request = archive_request(&s, &ids[1]);
        let (code, copy) = s.run("archive-copy", request, &[]);
        assert_eq!(code, 0, "{copy}");
        assert_eq!(read(&s.root, WIDGETS), source);
        let after_text = read(&s.root, ARCHIVE);
        let at = destination.find("<!-- stay:existing -->").unwrap();
        assert_eq!(
            after_text,
            format!(
                "{}{nl}{payload}{nl}{}",
                &destination[..at],
                &destination[at..]
            )
        );
        let after = Document::parse(&after_text).unwrap();
        assert_eq!(after.lists.len(), 1);
        assert_eq!(after.lists[0].items.len(), 2);
        assert!(matches!(
            after.resolve(&Selector::Id { id: ids[1].clone() }).unwrap(),
            Target::Item { list: 0, item: 1 }
        ));
        assert!(matches!(
            after
                .resolve(&Selector::Id {
                    id: "existing".into()
                })
                .unwrap(),
            Target::Block(_)
        ));
    }
}
