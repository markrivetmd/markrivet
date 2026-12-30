use markrivet_core::document::{Attach, Target};
use markrivet_core::edit::{self, Op, Planner};
use markrivet_core::{Document, Selector, Span};
use serde_json::json;

#[test]
fn a_top_level_run_separates_later_definitions_from_the_preceding_list() {
    let source = "- Item.\n<!-- stay:list -->\n\n[a]: /u\n<!-- stay:defs -->\n [b]: /v\n";
    let doc = Document::parse(source).unwrap();
    assert_eq!(doc.blocks.len(), 2);
    assert_eq!(doc.blocks[0].kind, "list");
    assert_eq!(doc.blocks[1].kind, "definition_run");
    assert_eq!(doc.blocks[0].region_end, source.find("\n\n").unwrap());
    assert_eq!(doc.markers[1].attach, Attach::Block(1));
    assert!(doc.blocks[1].span.slice(source).unwrap().ends_with(" [b]: /v"));
}

#[test]
fn indented_definitions_after_lists_keep_the_existing_extents_and_attachment() {
    for nl in ["\n", "\r\n"] {
        for item in ["-", "- Item. <!-- stay:item subhash=sha256:0 -->"] {
            for indent in [" ", "  ", "   "] {
                let source = format!("{item}\n\n{indent}[r]: /u\n<!-- stay:list -->\n")
                    .replace('\n', nl);
                let doc = Document::parse(&source).unwrap();
                assert_eq!(doc.blocks.len(), 1, "{source}");
                assert_eq!(doc.blocks[0].kind, "list");
                assert_eq!(doc.blocks[0].span, Span { start: 0, end: item.len() });
                assert_eq!(doc.lists[0].items[0].span, doc.blocks[0].span);
                let body = if item == "-" { "-" } else { "- Item." };
                assert_eq!(doc.block_hash(0), markstay::body_hash(body, None));
                let marker = doc.markers.iter().find(|m| m.lexical.id.as_deref() == Some("list")).unwrap();
                assert_eq!(marker.attach, Attach::Block(0));
                assert_eq!(doc.blocks[0].region_end, source.len() - nl.len());
            }
        }
    }
}

#[test]
fn nonfinal_item_definitions_keep_the_existing_item_digest() {
    for nl in ["\n", "\r\n"] {
        let first = "- A. <!-- stay:first subhash=sha256:0 -->";
        let source = format!("{first}\n\n  [r]: /u\n\n- B. <!-- stay:second subhash=sha256:0 -->\n").replace('\n', nl);
        let doc = Document::parse(&source).unwrap();
        assert_eq!(doc.blocks.len(), 1);
        assert_eq!(doc.lists[0].items[0].span, Span { start: 0, end: first.len() });
        assert_eq!(doc.item_body(0, 0), "A.");
        assert_eq!(doc.item_hash(0, 0), "e53657178cb6855ac4b2029197a64b0ce6af712b69433254ae18be74d224f991");
        assert!(doc.blocks[0].span.slice(&source).unwrap().contains("[r]: /u"));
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
