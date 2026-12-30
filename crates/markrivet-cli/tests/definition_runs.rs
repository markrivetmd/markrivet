//! Definition-run identity changes no file bytes on a refused edit.
mod common;
use common::*;
use markrivet_core::document::Target;
use markrivet_core::{Document, Selector};
use serde_json::{Value, json};
use std::path::Path;

#[test]
fn replacing_a_list_keeps_indented_definitions_and_their_existing_stay() {
    for nl in ["\n", "\r\n"] {
        for (item, indent) in [("-", "  "), ("- Item.", " ")] {
            let source = format!("{item}\n\n{indent}[r]: /u\n<!-- stay:owner -->\n\nNeighbor.\n<!-- stay:neighbor -->\n").replace('\n', nl);
            let root = fixture(&source);
            let owner = get(&root, "owner");
            let neighbor = get(&root, "neighbor");
            let (code, out) = rivet(
                &root,
                "set",
                json!({"path":"page.md","select":{"kind":"id","id":"owner"},"guard":owner["revision"],"content":"Changed.","allow_drop":true}),
            );
            assert_eq!(code, 0, "{out}");
            let expected = source.replacen(item, "Changed.", 1);
            assert_eq!(read(&root, "page.md"), expected);
            assert_eq!(get(&root, "neighbor")["revision"], neighbor["revision"]);
            let doc = Document::parse(&expected).unwrap();
            let Target::Block(block) = doc.resolve(&Selector::Id { id: "owner".into() }).unwrap()
            else {
                panic!("block")
            };
            assert_eq!(doc.blocks[block].kind, "paragraph");
        }
    }
}

#[test]
fn definition_run_pages_keep_mixed_outline_order_and_guards() {
    for nl in ["\n", "\r\n"] {
        let source = "# One\n<!-- stay:one -->\n\n[a]: /u\n<!-- stay:refs1 -->\n\n## Two\n<!-- stay:two -->\n\n[b]: /v\n<!-- stay:refs2 -->\n\n- Item. <!-- stay:item subhash=sha256:a07f623e6329 -->\n<!-- stay:list -->\n".replace('\n', nl);
        let root = fixture(&source);
        let (code, full) = rivet(&root, "map", json!({"path":"page.md","items":true}));
        assert_eq!(code, 0, "{full}");
        let mut entries = vec![];
        let mut cursor = Value::Null;
        loop {
            let (code, page) = rivet(
                &root,
                "map",
                json!({"path":"page.md","items":true,"limit":1,"cursor":cursor}),
            );
            assert_eq!(code, 0, "{page}");
            assert_eq!(page["total"], full["total"]);
            assert_eq!(page["diagnostics"], full["diagnostics"]);
            entries.extend(page["outline"].as_array().unwrap().iter().cloned());
            cursor = page["next_cursor"].clone();
            if cursor.is_null() {
                break;
            }
        }
        assert_eq!(entries, *full["outline"].as_array().unwrap());
        assert_eq!(read(&root, "page.md"), source);
    }
}

#[test]
fn sections_keep_their_parser_boundaries_before_definition_prefixed_headings() {
    for nl in ["\n", "\r\n"] {
        let source = "# Top\n\n## A\n<!-- stay:sec00001 -->\n\nText.\n\n[r]: /u\nB\n---\n<!-- stay:sec00002 -->\n\nSee [r].\n".replace('\n', nl);
        for command in ["delete", "set"] {
            let root = fixture(&source);
            let before_b = get(&root, "sec00002");
            let a_start = source.find("## A").unwrap();
            let a_end = source.find("[r]:").unwrap();
            let old_guard = markrivet_core::revision(
                "section",
                "sec00001",
                &source.as_bytes()[a_start..a_end],
                &[],
            );
            assert_eq!(get(&root, "sec00001")["revision"], old_guard);
            let mut request =
                json!({"path":"page.md","select":{"kind":"id","id":"sec00001"},"guard":old_guard});
            let expected = if command == "delete" {
                format!("{}{}", &source[..a_start], &source[a_end..])
            } else {
                request["part"] = json!("body");
                request["content"] = json!("\nChanged.\n\n");
                source.replace("Text.", "Changed.")
            };
            let (exit, out) = rivet(&root, command, request);
            assert_eq!(exit, 0, "{out}");
            assert_eq!(read(&root, "page.md"), expected);
            assert_eq!(get(&root, "sec00002")["revision"], before_b["revision"]);
            assert!(
                get(&root, "sec00002")["text"]
                    .as_str()
                    .unwrap()
                    .starts_with("[r]: /u")
            );
        }
    }
}

#[test]
fn section_writes_keep_runs_on_their_side_of_the_original_boundary() {
    for nl in ["\n", "\r\n"] {
        for indent in ["", " ", "   "] {
            let source = format!("# Top\n\n## A\n<!-- stay:sec00001 -->\n\nText.\n\n[r]: /u\n<!-- stay:run hash=sha256:6976f06631a5 -->\n{indent}[s]: /v\nB\n---\n<!-- stay:sec00002 -->\n\nBody.\n").replace('\n', nl);
            let boundary = source.find(&format!("{indent}[s]:")).unwrap();
            for action in ["delete_b", "delete_a", "append", "insert"] {
                let command = if action.starts_with("delete") {
                    "delete"
                } else {
                    action
                };
                let root = fixture(&source);
                let before = Document::parse(&source).unwrap();
                let Target::Block(run) =
                    before.resolve(&Selector::Id { id: "run".into() }).unwrap()
                else {
                    panic!("run")
                };
                assert!(before.block_hash(run).starts_with("6976f06631a5"));
                assert!(before.blocks[run].region_end < boundary);
                let target = if action == "delete_b" {
                    "sec00002"
                } else {
                    "sec00001"
                };
                let before_b = get(&root, "sec00002");
                let mut request = json!({"path":"page.md","select":{"kind":"id","id":target},"guard":get(&root, target)["revision"]});
                if command == "append" {
                    request["content"] = json!("Added.");
                } else if command == "insert" {
                    request["position"] = json!("end");
                    request["content"] = json!("### Added\n\nBody.");
                }
                let (exit, out) = rivet(&root, command, request);
                assert_eq!(exit, 0, "{command}: {out}");
                let after = read(&root, "page.md");
                if action == "delete_b" {
                    assert_eq!(after, source[..boundary]);
                } else if action == "delete_a" {
                    assert_eq!(
                        after,
                        format!(
                            "{}{}",
                            &source[..source.find("## A").unwrap()],
                            &source[boundary..]
                        )
                    );
                    assert_eq!(get(&root, "sec00002")["revision"], before_b["revision"]);
                } else {
                    let added = if command == "append" {
                        "Added."
                    } else {
                        "### Added\n\nBody."
                    };
                    assert_eq!(
                        after,
                        format!(
                            "{}{nl}{}{nl}{nl}{}",
                            &source[..boundary],
                            added.replace('\n', nl),
                            &source[boundary..]
                        )
                    );
                    assert_eq!(get(&root, "sec00002")["revision"], before_b["revision"]);
                }
                let doc = Document::parse(&after).unwrap();
                if action == "delete_a" {
                    assert!(doc.resolve(&Selector::Id { id: "run".into() }).is_err());
                    continue;
                }
                let Target::Block(run) = doc.resolve(&Selector::Id { id: "run".into() }).unwrap()
                else {
                    panic!("run")
                };
                assert_eq!(doc.blocks[run].kind, "definition_run");
                assert_eq!(
                    doc.block_hash(run),
                    markrivet_core::Document::parse("[r]: /u\n")
                        .unwrap()
                        .block_hash(0)
                );
            }
        }
    }
}

#[test]
fn section_insertion_accepts_only_its_own_consumed_definition_prefix() {
    for nl in ["\n", "\r\n"] {
        for stamp in [false, true] {
            let source = "# Top\n<!-- stay:parent01 -->\n\nKeep.\n<!-- stay:keep0001 -->\n"
                .replace('\n', nl);
            let root = fixture(&source);
            let parent = get(&root, "parent01");
            let keep = get(&root, "keep0001");
            let mut request = json!({"path":"page.md","select":{"kind":"id","id":"parent01"},"guard":parent["revision"],"position":"end","stamp":stamp,"content":"[r]: /u\n\nTitle\n---"});
            refused(&root, "insert", request.clone(), "invalid_content");
            request["content"] = json!("[r]: /u\nTitle\n---\n\nSee [r].");
            let (exit, out) = rivet(&root, "insert", request);
            assert_eq!(exit, 0, "{out}");
            let after = read(&root, "page.md");
            assert!(after.starts_with(&source));
            assert_eq!(get(&root, "keep0001")["revision"], keep["revision"]);
            let doc = Document::parse(&after).unwrap();
            assert_eq!(doc.sections.len(), 2);
            let child = &doc.sections[1];
            assert_eq!(child.path, ["Top", "Title"]);
            assert_eq!(child.whole.start, after.find("[r]:").unwrap());
            assert_eq!(child.heading.start, after.find("Title").unwrap());
            assert_eq!(doc.section_ids(1).len(), usize::from(stamp));
            assert_eq!(
                &after[child.whole.start..child.heading.start],
                format!("[r]: /u{nl}")
            );
            if stamp {
                let marker = &doc.markers[doc.blocks[child.block].markers[0]];
                assert_eq!(
                    doc.file_line(marker.lexical.span.start),
                    doc.file_line(after.find("---").unwrap()) + 1
                );
            }
        }
    }
}

fn fixture(source: &str) -> std::path::PathBuf {
    let root = scratch("definition-runs");
    std::fs::create_dir_all(root.join(".rivet")).unwrap();
    std::fs::write(root.join(".rivet/project.json"), "{\"collections\":{}}\n").unwrap();
    std::fs::write(root.join("page.md"), source).unwrap();
    root
}

fn get(root: &Path, id: &str) -> Value {
    let (code, out) = rivet(
        root,
        "get",
        json!({"path":"page.md","select":{"kind":"id","id":id}}),
    );
    assert_eq!(code, 0, "{out}");
    out
}

fn health(root: &Path, strict: bool) -> (i32, Value) {
    // Doctor requires a configured collection. Keep its synthetic tracker
    // separate from the unbound page used to exercise native writes.
    let health_root = project("definition-health");
    let source = format!("{}\n## Action\n", read(root, "page.md"));
    std::fs::write(health_root.join(WIDGETS), &source).unwrap();
    let out = rivet(
        &health_root,
        "doctor",
        json!({"paths":[WIDGETS],"strict":strict}),
    );
    assert_eq!(read(&health_root, WIDGETS), source);
    assert_eq!(out.1["complete"], true, "{}", out.1);
    out
}

fn refused(root: &Path, command: &str, request: Value, code: &str) -> Value {
    let bytes = std::fs::read(root.join("page.md")).unwrap();
    let (exit, out) = rivet(root, command, request);
    assert_eq!(exit, 2, "{command}: {out}");
    assert_eq!(out["error"]["code"], code, "{out}");
    assert_eq!(std::fs::read(root.join("page.md")).unwrap(), bytes, "{out}");
    out
}

#[test]
fn reattached_run_is_read_refresh_only_and_manual_migration_restores_the_old_edit() {
    for nl in ["\n", "\r\n"] {
        for bom in ["", "\u{feff}"] {
            let source = format!("{bom}Paragraph.\n\n[r]: /u\n<!-- stay:run00001 hash=sha256:000000000000 -->\n[s]: /v\n\nNeighbor.\n<!-- stay:other001 -->\n").replace('\n', nl);
            let root = fixture(&source);
            let run = get(&root, "run00001");
            assert_eq!(run["target"]["line"], 3);
            assert!(run["text"].as_str().unwrap().starts_with("[r]: /u"));
            assert!(run["text"].as_str().unwrap().contains("[s]: /v"));
            let select = json!({"kind":"id","id":"run00001"});
            for (command, extra) in [
                ("set", json!({"content":"Changed paragraph."})),
                ("delete", json!({})),
                ("insert", json!({"position":"end","content":"- inserted"})),
                ("append", json!({"content":"More."})),
                ("stamp", json!({})),
                ("rejoin", json!({"line":3})),
            ] {
                let mut req = json!({"path":"page.md","select":select,"guard":run["revision"]});
                req.as_object_mut()
                    .unwrap()
                    .extend(extra.as_object().unwrap().clone());
                let out = refused(&root, command, req, "unsupported_syntax");
                let message = out["error"]["message"].as_str().unwrap();
                assert!(message.contains("now names the link definitions"), "{out}");
                assert!(message.contains("read again and retry"), "{out}");
            }
            let (exit, map) = rivet(&root, "map", json!({"path":"page.md"}));
            assert_eq!(exit, 0, "{map}");
            assert!(
                map["outline"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|e| e["block"] == "definition_run")
            );
            let (exit, found) = rivet(&root, "find", json!({"path":"page.md","text":"[s]:"}));
            assert_eq!(exit, 0, "{found}");
            assert_eq!(found["matches"][0]["id"], "run00001", "{found}");
            assert_eq!(found["matches"][0]["revision"], run["revision"]);
            refused(
                &root,
                "drop-stay",
                json!({"path":"page.md","id":"run00001","guard":map["revision"]}),
                "unsupported_syntax",
            );
            let (exit, before_health) = health(&root, true);
            assert_eq!(exit, 4, "{before_health}");
            assert!(
                before_health["diagnostics"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|d| d["code"] == "evidence_drift" && d["id"] == "run00001"),
                "{before_health}"
            );
            assert!(
                before_health["diagnostics"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|d| d["code"] != "orphan_marker"),
                "{before_health}"
            );
            let (exit, refreshed) = rivet(
                &root,
                "refresh",
                json!({"path":"page.md","guard":map["revision"],"select":[{"id":"run00001","expect":"000000000000"}]}),
            );
            assert_eq!(exit, 0, "{refreshed}");
            let doc =
                Document::parse(&std::fs::read_to_string(root.join("page.md")).unwrap()).unwrap();
            let Target::Block(b) = doc
                .resolve(&Selector::Id {
                    id: "run00001".into(),
                })
                .unwrap()
            else {
                panic!("run")
            };
            assert_eq!(doc.blocks[b].kind, "definition_run");
            let fresh = &doc.block_hash(b)[..12];
            assert_eq!(doc.source, source.replace("000000000000", fresh));
            let (exit, health) = health(&root, false);
            assert!(exit == 0 || exit == 4, "{health}");
            assert!(
                health["diagnostics"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|d| d["code"] != "orphan_marker" && d["code"] != "evidence_drift"),
                "{health}"
            );
            let neighbor = get(&root, "other001");
            let (exit, changed) = rivet(
                &root,
                "set",
                json!({"path":"page.md","select":{"kind":"id","id":"other001"},"guard":neighbor["revision"],"content":"Changed neighbor."}),
            );
            assert_eq!(exit, 0, "{changed}");
            let after = std::fs::read_to_string(root.join("page.md")).unwrap();
            assert_eq!(after, doc.source.replace("Neighbor.", "Changed neighbor."));
            assert_eq!(
                get(&root, "run00001")["revision"],
                get_revision(&doc, "run00001")
            );
            let moved = format!("{bom}Paragraph.\n<!-- stay:run00001 -->\n\n[r]: /u\n[s]: /v\n\nNeighbor.\n<!-- stay:other001 -->\n").replace('\n', nl);
            std::fs::write(root.join("page.md"), &moved).unwrap();
            let old = get(&root, "run00001");
            let (exit, out) = rivet(
                &root,
                "set",
                json!({"path":"page.md","select":select,"guard":old["revision"],"content":"Changed paragraph."}),
            );
            assert_eq!(exit, 0, "{out}");
            assert_eq!(
                std::fs::read_to_string(root.join("page.md")).unwrap(),
                moved.replace("Paragraph.", "Changed paragraph.")
            );
        }
    }
}

fn get_revision(doc: &Document, id: &str) -> String {
    doc.target_revision(doc.resolve(&Selector::Id { id: id.into() }).unwrap())
}

#[test]
fn block_replacement_keeps_the_old_definition_eligibility() {
    for nl in ["\n", "\r\n"] {
        let source = "Paragraph.\n<!-- stay:block001 -->\n\nKeep.\n<!-- stay:keep0001 -->\n"
            .replace('\n', nl);
        let root = fixture(&source);
        let block = get(&root, "block001");
        refused(
            &root,
            "set",
            json!({"path":"page.md","select":{"kind":"id","id":"block001"},"guard":block["revision"],"content":"[r]: /u"}),
            "invalid_content",
        );
        for content in ["[r]: /u\nText.", "[r]: /u\n\nText."] {
            std::fs::write(root.join("page.md"), &source).unwrap();
            let (exit, out) = rivet(
                &root,
                "set",
                json!({"path":"page.md","select":{"kind":"id","id":"block001"},"guard":block["revision"],"content":content}),
            );
            assert_eq!(exit, 0, "{out}");
            assert_eq!(
                std::fs::read_to_string(root.join("page.md")).unwrap(),
                source.replacen("Paragraph.", &content.replace('\n', nl), 1)
            );
            assert_eq!(
                get(&root, "keep0001")["text"],
                format!("Keep.{nl}<!-- stay:keep0001 -->")
            );
        }
    }
}

#[test]
fn deletion_before_definitions_keeps_the_nonwhitespace_refusal() {
    for nl in ["\n", "\r\n"] {
        let source =
            "Paragraph.\n<!-- stay:block001 -->\n\n[r]: /u\n\nKeep.\n<!-- stay:keep0001 -->\n"
                .replace('\n', nl);
        let root = fixture(&source);
        let block = get(&root, "block001");
        let out = refused(
            &root,
            "delete",
            json!({"path":"page.md","select":{"kind":"id","id":"block001"},"guard":block["revision"]}),
            "unsupported_syntax",
        );
        assert!(
            out["error"]["message"]
                .as_str()
                .unwrap()
                .contains("outside the target guard")
        );
    }
}

#[test]
fn deleting_before_a_definition_prefix_keeps_the_old_next_parser_boundary() {
    for tail in [
        "[r]: /u\nText.\n<!-- stay:next0001 -->\n",
        "[r]: /u\nTitle\n---\n<!-- stay:next0001 -->\n",
    ] {
        for nl in ["\n", "\r\n"] {
            let source = format!("Remove.\n<!-- stay:block001 -->\n\n{tail}").replace('\n', nl);
            let root = fixture(&source);
            let guard = get(&root, "block001")["revision"].clone();
            let survivor = get(&root, "next0001")["revision"].clone();
            let (exit, out) = rivet(
                &root,
                "delete",
                json!({"path":"page.md","select":{"kind":"id","id":"block001"},"guard":guard}),
            );
            assert_eq!(exit, 0, "{out}");
            assert_eq!(
                std::fs::read_to_string(root.join("page.md")).unwrap(),
                tail.replace('\n', nl)
            );
            assert_eq!(get(&root, "next0001")["revision"], survivor);
        }
    }
}

#[test]
fn a_definition_first_document_keeps_its_bom_and_run_during_a_neighbor_write() {
    for nl in ["\n", "\r\n"] {
        let source =
            "\u{feff}[r]: /u\n<!-- stay:defs0001 -->\n\nParagraph.\n<!-- stay:para0001 -->\n"
                .replace('\n', nl);
        let root = fixture(&source);
        let before = get(&root, "defs0001");
        assert_eq!(before["target"]["line"], 1);
        let paragraph = get(&root, "para0001");
        let (exit, out) = rivet(
            &root,
            "set",
            json!({"path":"page.md","select":{"kind":"id","id":"para0001"},"guard":paragraph["revision"],"content":"Changed paragraph."}),
        );
        assert_eq!(exit, 0, "{out}");
        assert_eq!(
            std::fs::read_to_string(root.join("page.md")).unwrap(),
            source.replace("Paragraph.", "Changed paragraph.")
        );
        assert_eq!(get(&root, "defs0001")["revision"], before["revision"]);
    }
}

#[test]
fn a_run_refusal_names_its_batch_operation_and_preserves_the_whole_preimage() {
    let source =
        "Paragraph.\n\n[r]: /u\n<!-- stay:defs0001 -->\n\nNeighbor.\n<!-- stay:other001 -->\n";
    let root = fixture(source);
    let run = get(&root, "defs0001");
    let neighbor = get(&root, "other001");
    let out = refused(
        &root,
        "write",
        json!({"path":"page.md","ops":[
            {"op":"set","select":{"kind":"id","id":"other001"},"guard":neighbor["revision"],"content":"Changed neighbor."},
            {"op":"delete","select":{"kind":"id","id":"defs0001"},"guard":run["revision"]}
        ]}),
        "unsupported_syntax",
    );
    assert_eq!(out["error"]["path"], "page.md");
    assert!(
        out["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("op 1:"),
        "{out}"
    );
}
