use markrivet_core::document::{Attach, Target};
use markrivet_core::edit::{self, Op, Planner};
use markrivet_core::{Document, Selector, Span};
use serde_json::json;

#[test]
fn definition_runs_stop_at_section_prefixes_but_join_at_paragraph_prefixes() {
    for nl in ["\n", "\r\n"] {
        for heading in [false, true] {
            let end = if heading { "B\n---\n" } else { "Text.\n" };
            let source =
                format!("## A\n\n[r]: /u\n<!-- stay:run -->\n[s]: /v\n{end}").replace('\n', nl);
            let doc = Document::parse(&source).unwrap();
            let Target::Block(run) = doc.resolve(&Selector::Id { id: "run".into() }).unwrap()
            else {
                panic!("run")
            };
            assert_eq!(doc.blocks[run].kind, "definition_run");
            assert_eq!(
                doc.blocks
                    .iter()
                    .filter(|b| b.kind == "definition_run")
                    .count(),
                if heading { 2 } else { 1 }
            );
            assert_eq!(
                doc.block_hash(run),
                markstay::body_hash(
                    if heading {
                        "[r]: /u"
                    } else {
                        "[r]: /u\n\n[s]: /v"
                    },
                    None
                )
            );
            if heading {
                assert_eq!(doc.sections[1].whole.start, source.find("[s]:").unwrap());
                assert!(doc.blocks[run].region_end < doc.sections[1].whole.start);
            }
        }
    }
}

#[test]
fn indented_prefixes_after_markers_keep_their_original_ownership() {
    for nl in ["\n", "\r\n"] {
        for prefix in ["", "[a]: /u\n<!-- stay:refs -->\n"] {
            let source = format!("{prefix} [b]: /v\nText.\n<!-- stay:text -->\n").replace('\n', nl);
            let doc = Document::parse(&source).unwrap();
            if prefix.is_empty() {
                assert_eq!(doc.blocks.len(), 1);
                assert_eq!(doc.blocks[0].span.start, 0);
            } else {
                assert_eq!(doc.blocks.len(), 2);
                assert_eq!(doc.blocks[0].kind, "definition_run");
                assert_eq!(doc.blocks[0].span.slice(&source), Some("[a]: /u"));
                assert_eq!(doc.blocks[1].span.start, prefix.replace('\n', nl).len());
            }
        }
    }
}

#[test]
fn a_marker_keeps_later_indented_definitions_out_of_the_run() {
    let source = "- Item.\n<!-- stay:list -->\n\n[a]: /u\n<!-- stay:defs -->\n [b]: /v\n";
    let doc = Document::parse(source).unwrap();
    assert_eq!(doc.blocks.len(), 2);
    assert_eq!(doc.blocks[0].kind, "list");
    assert_eq!(doc.blocks[1].kind, "definition_run");
    assert_eq!(doc.blocks[0].region_end, source.find("\n\n").unwrap());
    assert_eq!(doc.markers[1].attach, Attach::Block(1));
    assert_eq!(doc.blocks[1].span.slice(source), Some("[a]: /u"));
}

#[test]
fn unindented_definitions_below_an_indented_group_stay_out_of_the_run() {
    let source = "[a]: /u\n<!-- stay:refs -->\n [b]: /v\n[c]: /w\n<!-- stay:more -->\n";
    let doc = Document::parse(source).unwrap();
    assert_eq!(doc.blocks.len(), 1);
    assert_eq!(doc.blocks[0].kind, "definition_run");
    assert_eq!(doc.blocks[0].span, Span { start: 0, end: 7 });
    assert_eq!(doc.block_hash(0), markstay::body_hash("[a]: /u", None));
    assert_eq!(doc.markers.len(), 2);
    assert_eq!(doc.markers[0].attach, Attach::Block(0));
    assert_eq!(doc.markers[1].attach, Attach::Block(0));
}

#[test]
fn indented_definitions_after_markers_remain_in_setext_titles_and_paths() {
    let source = "# A\n\n[r]: /u\n<!-- stay:run -->\n [s]: /v\nB\n---\n";
    let doc = Document::parse(source).unwrap();
    let section = &doc.sections[1];
    let heading = doc.blocks[section.block].heading.as_ref().unwrap();
    assert_eq!(heading.title_text, "[s]: /v\nB");
    assert_eq!(section.path, vec!["A", "[s]: /v\nB"]);
    assert_eq!(
        doc.resolve(&Selector::HeadingPath {
            path: section.path.clone(),
        })
        .unwrap(),
        Target::Section(1)
    );
}

#[test]
fn directly_following_indented_definitions_remain_in_the_run() {
    for nl in ["\n", "\r\n"] {
        for indent in [" ", "   "] {
            let definitions = format!("[a]: /u\n{indent}[b]: /v").replace('\n', nl);
            let source = format!("{definitions}{nl}Text.{nl}");
            let doc = Document::parse(&source).unwrap();
            assert_eq!(doc.blocks.len(), 2);
            assert_eq!(doc.blocks[0].kind, "definition_run");
            assert_eq!(
                doc.blocks[0].span.slice(&source),
                Some(definitions.as_str())
            );
            assert_eq!(doc.blocks[1].span.start, source.find("Text.").unwrap());
        }
    }
}

#[test]
fn indented_definitions_after_lists_keep_the_existing_extents_and_attachment() {
    for nl in ["\n", "\r\n"] {
        for item in ["-", "- Item. <!-- stay:item subhash=sha256:0 -->"] {
            for indent in [" ", "  ", "   "] {
                let source =
                    format!("{item}\n\n{indent}[r]: /u\n<!-- stay:list -->\n").replace('\n', nl);
                let doc = Document::parse(&source).unwrap();
                assert_eq!(doc.blocks.len(), 1, "{source}");
                assert_eq!(doc.blocks[0].kind, "list");
                let end = if item != "-" && indent.len() >= 2 {
                    source.find("<!-- stay:list").unwrap() - nl.len()
                } else {
                    item.len()
                };
                assert_eq!(doc.blocks[0].span, Span { start: 0, end });
                assert_eq!(doc.lists[0].items[0].span, doc.blocks[0].span);
                let digest = match (item == "-", indent.len()) {
                    (true, _) => "3973e022e93220f9212c18d0d0c543ae7c309e46640da93a4a0314de999f5112",
                    (false, 1) => {
                        "1f7af99d7347acc9818bb06ac3fd705f1dda9b9ff8ebcf344ad12653173a0944"
                    }
                    (false, 2) => {
                        "1d969449566846e35afafecf795e46a1b772edef6503c53c47d8417b5bb792a5"
                    }
                    _ => "f4ce08562489e26de1b25a653e28cd0c1590bc5f0971bdbb2f6d76432614ef1e",
                };
                assert_eq!(doc.block_hash(0), digest);
                let marker = doc
                    .markers
                    .iter()
                    .find(|m| m.lexical.id.as_deref() == Some("list"))
                    .unwrap();
                assert_eq!(marker.attach, Attach::Block(0));
                assert_eq!(doc.blocks[0].region_end, source.len() - nl.len());
            }
        }
    }
}

#[test]
fn a_run_migration_keeps_the_preceding_lists_native_guard() {
    for nl in ["\n", "\r\n"] {
        for item in ["- Item.", "- Item. <!-- stay:list -->"] {
            let source = format!("{item}\n\n[r]: /u\n<!-- stay:run -->\n").replace('\n', nl);
            let doc = Document::parse(&source).unwrap();
            let list = Target::Block(doc.lists[0].block);
            let end = source.len() - nl.len();
            assert_eq!(doc.target_span(list).0, Span { start: 0, end });
            let identity = if item.contains("stay:list") {
                "list"
            } else {
                "run"
            };
            assert_eq!(
                doc.target_revision(list),
                markrivet_core::revision("list", identity, &source.as_bytes()[..end], &[])
            );
            assert_eq!(
                doc.block_hash(doc.lists[0].block),
                markstay::body_hash("- Item.", None)
            );
            let Target::Block(run) = doc.resolve(&Selector::Id { id: "run".into() }).unwrap()
            else {
                panic!("run")
            };
            assert_eq!(doc.blocks[run].kind, "definition_run");
        }
    }
}

#[test]
fn sole_item_deletion_keeps_the_original_guarded_list_trailer() {
    for nl in ["\n", "\r\n"] {
        for foreign in [false, true] {
            let extra = if foreign {
                "<!-- stay:foreign subhash=sha256:0 -->\n"
            } else {
                ""
            };
            let source = format!("# State\n\n- Item. <!-- stay:item subhash=sha256:a07f623e6329 -->\n\n[r]: /u\n<!-- stay:run -->\n{extra}\nNeighbor.\n<!-- stay:neighbor -->\n").replace('\n', nl);
            let doc = Document::parse(&source).unwrap();
            let select = Selector::Id { id: "item".into() };
            let item = doc.resolve(&select).unwrap();
            let Target::Item { list, .. } = item else {
                panic!("item")
            };
            let list = Target::Block(doc.lists[list].block);
            let neighbor = doc
                .resolve(&Selector::Id {
                    id: "neighbor".into(),
                })
                .unwrap();
            let op: Op = serde_json::from_value(json!({"op":"delete","select":select,"guard":doc.target_revision(item),"list":{"guard":doc.target_revision(list)}})).unwrap();
            let change = Planner::new(&doc).structural(&op);
            if foreign {
                let Err(error) = change else {
                    panic!("foreign trailer accepted")
                };
                assert_eq!(error.code, markrivet_core::ErrorCode::ListTrailerRefused);
            } else {
                let outcome = edit::plan(&doc, vec![change.unwrap()]).unwrap();
                let expected = "# State\n\nNeighbor.\n<!-- stay:neighbor -->\n".replace('\n', nl);
                assert_eq!(outcome.candidate, expected);
                let after = Document::parse(&outcome.candidate).unwrap();
                let kept = after
                    .resolve(&Selector::Id {
                        id: "neighbor".into(),
                    })
                    .unwrap();
                assert_eq!(after.target_revision(kept), doc.target_revision(neighbor));
            }
        }
    }
}

#[test]
fn nonfinal_item_definitions_keep_the_existing_item_digest() {
    for nl in ["\n", "\r\n"] {
        let first = "- A. <!-- stay:first subhash=sha256:0 -->";
        let source =
            format!("{first}\n\n  [r]: /u\n\n- B. <!-- stay:second subhash=sha256:0 -->\n")
                .replace('\n', nl);
        let doc = Document::parse(&source).unwrap();
        assert_eq!(doc.blocks.len(), 1);
        assert_eq!(
            doc.lists[0].items[0].span,
            Span {
                start: 0,
                end: first.len()
            }
        );
        assert_eq!(doc.item_body(0, 0), "A.");
        assert_eq!(
            doc.item_hash(0, 0),
            "e53657178cb6855ac4b2029197a64b0ce6af712b69433254ae18be74d224f991"
        );
        assert!(
            doc.blocks[0]
                .span
                .slice(&source)
                .unwrap()
                .contains("[r]: /u")
        );
        assert_eq!(doc.markers[0].attach, Attach::Item { list: 0, item: 0 });
        assert_eq!(doc.markers[1].attach, Attach::Item { list: 0, item: 1 });
    }
}

#[test]
fn a_consumed_prefix_edit_keeps_the_merged_runs_marker_above_it() {
    for nl in ["\n", "\r\n"] {
        let source = "# State\n<!-- stay:state -->\n\n[a]: /u\n<!-- stay:refs hash=sha256:000000000000 -->\n[b]: /v\nText.\n".replace('\n', nl);
        let doc = Document::parse(&source).unwrap();
        let select = Selector::Id { id: "state".into() };
        let guard = doc.target_revision(doc.resolve(&select).unwrap());
        let op: Op = serde_json::from_value(
            json!({"op":"replace_in_section","select":select,"guard":guard,"old":"/v","new":"/w"}),
        )
        .unwrap();
        let change = Planner::new(&doc).structural(&op).unwrap();
        let out = edit::plan(&doc, vec![change]).unwrap();
        let fresh = markstay::body_hash("[a]: /u\n\n[b]: /w", Some(12));
        assert_eq!(
            out.candidate,
            source.replace("/v", "/w").replace("000000000000", &fresh)
        );
        let after = Document::parse(&out.candidate).unwrap();
        let Target::Block(run) = after.resolve(&Selector::Id { id: "refs".into() }).unwrap() else {
            panic!("run")
        };
        assert_eq!(after.blocks[run].kind, "definition_run");
        assert_eq!(after.block_hash(run)[..12], fresh);
    }
}

#[test]
fn wrapped_links_do_not_hide_a_consumed_definition_prefix() {
    for nl in ["\n", "\r\n"] {
        for text in [
            "See [the docs][guide\nref] now.",
            "See [docs](\n/u\n\"title\") now.",
        ] {
            for underline in ["", "\n---"] {
                let source = format!(
                    "[a]: /u\n{text}{underline}\n<!-- stay:wrapped -->\n\n[guide ref]: /g\n"
                )
                .replace('\n', nl);
                let doc = Document::parse(&source).unwrap();
                assert_eq!(doc.blocks.len(), 3, "{source}");
                assert_eq!(doc.blocks[0].kind, "definition_run");
                assert_eq!(doc.blocks[0].span.slice(&source), Some("[a]: /u"));
                assert_eq!(doc.blocks[1].span.start, source.find("See").unwrap());
                assert_eq!(
                    doc.block_hash(1),
                    markstay::body_hash(&format!("{text}{underline}"), None)
                );
                assert_eq!(doc.markers[0].attach, Attach::Block(1));
            }
        }
    }
}

#[test]
fn bom_offsets_and_hashes_keep_one_mark_out_of_the_document() {
    for nl in ["\n", "\r\n"] {
        let source = "\u{feff}[a]: /one\n<!-- stay:defs -->\n[b]: /two\n".replace('\n', nl);
        let doc = Document::parse(&source).unwrap();
        assert_eq!(doc.bom, 3);
        assert_eq!(doc.blocks.len(), 1);
        assert_eq!(doc.blocks[0].kind, "definition_run");
        assert_eq!(
            doc.blocks[0].span,
            Span {
                start: 3,
                end: source.len() - nl.len()
            }
        );
        assert_eq!(doc.file_line(doc.blocks[0].span.start), 1);
        assert_eq!(
            doc.markers[0].lexical.span.start,
            source.find("<!--").unwrap()
        );
        assert_eq!(doc.markers[0].attach, Attach::Block(0));
        assert_eq!(
            doc.block_hash(0),
            markstay::body_hash("[a]: /one\n\n[b]: /two", None)
        );
        let double =
            Document::parse(&"\u{feff}\u{feff}Text.\n<!-- stay:body -->\n".replace('\n', nl))
                .unwrap();
        assert_eq!(
            double.block_hash(0),
            markstay::body_hash("\u{feff}Text.", None)
        );
    }
    assert!(Document::parse("\u{feff}").unwrap().blocks.is_empty());
    let orphan = Document::parse("\u{feff}<!-- stay:orphan -->\n").unwrap();
    assert!(orphan.blocks.is_empty());
    assert_eq!(orphan.markers[0].attach, Attach::Orphan);
}

#[test]
fn definitions_trim_setext_titles_and_keep_list_indices_and_child_stays() {
    let source = "[a]: /one\nTitle\n---\n<!-- stay:heading -->\n\n[b]: /two\n\n- first <!-- stay:item subhash=sha256:0 -->\n<!-- stay:list -->\n";
    let doc = Document::parse(source).unwrap();
    assert_eq!(
        doc.blocks.iter().map(|b| b.kind).collect::<Vec<_>>(),
        vec!["definition_run", "heading", "definition_run", "list"]
    );
    assert_eq!(doc.sections[0].path, vec!["Title"]);
    assert_eq!(doc.sections[0].heading.start, source.find("Title").unwrap());
    assert_eq!(doc.lists[0].block, 3);
    assert_eq!(
        doc.resolve(&Selector::Id { id: "item".into() }).unwrap(),
        Target::Item { list: 0, item: 0 }
    );
}

#[test]
fn paragraph_operations_keep_the_consumed_definition_prefix_permission() {
    for nl in ["\n", "\r\n"] {
        for prefix in ["[ref]: /url\nprose", "[ref]: /url\n\nprose"] {
            let source = format!(
                "# State\n<!-- stay:state -->\n\n{prefix}\n\nUntouched.\n<!-- stay:other -->\n"
            )
            .replace('\n', nl);
            let doc = Document::parse(&source).unwrap();
            let select = Selector::HeadingPath {
                path: vec!["State".into()],
            };
            let guard = doc.target_revision(doc.resolve(&select).unwrap());
            let op: Op = serde_json::from_value(json!({"op":"replace_in_section","select":select,"guard":guard,"old":"/url","new":"/changed"})).unwrap();
            let change = Planner::new(&doc).structural(&op);
            if prefix.contains("\n\n") {
                // A detached definition was never part of a parser paragraph.
                assert!(
                    matches!(change, Err(e) if e.code == markrivet_core::ErrorCode::UnsupportedSyntax)
                );
            } else {
                let out = edit::plan(&doc, vec![change.unwrap()]).unwrap();
                assert_eq!(out.candidate, source.replace("/url", "/changed"));
            }
        }
        let source = "# State\n\n[ref]: /url\nprose\n\nUntouched.\n".replace('\n', nl);
        let doc = Document::parse(&source).unwrap();
        let select = Selector::HeadingPath {
            path: vec!["State".into()],
        };
        let guard = doc.target_revision(doc.resolve(&select).unwrap());
        let old = format!("[ref]: /url{nl}prose");
        let op: Op = serde_json::from_value(
            json!({"op":"remove_paragraph_in_section","select":select,"guard":guard,"old":old}),
        )
        .unwrap();
        let change = Planner::new(&doc).structural(&op).unwrap();
        let out = edit::plan(&doc, vec![change]).unwrap();
        assert_eq!(out.candidate, source.replace(&old, ""));
    }
}
