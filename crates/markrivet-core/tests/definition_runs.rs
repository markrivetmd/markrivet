use markrivet_core::document::{Attach, Target};
use markrivet_core::edit::{self, Op, Planner};
use markrivet_core::{Document, Selector, Span};
use serde_json::json;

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
