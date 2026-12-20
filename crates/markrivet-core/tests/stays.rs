//! Marker repair: `stamp_list` adds the container stay a list lacks, with no other
//! byte, marker or structure changed.
use markrivet_core::document::Target;
use markrivet_core::edit::{self, Op, Outcome, Planner};
use markrivet_core::{Diagnostic, Document, ErrorCode, Selector};

fn run(src: &str, op: Op) -> Result<Outcome, Diagnostic> {
    let doc = Document::parse(src).unwrap();
    let change = Planner::new(&doc).structural(&op)?;
    edit::plan(&doc, vec![change])
}

/// `text` with every digest value zeroed: they follow what a write placed.
fn zeroed(text: &str) -> String {
    let mut parts = text.split("sha256:");
    let mut out = parts.next().unwrap().to_string();
    for part in parts {
        out.push_str("sha256:000000000000");
        out.push_str(&part[12..]);
    }
    out
}

/// The source as LF, as CRLF, after a BOM and without its final newline.
fn spellings(src: &str) -> [String; 4] {
    [
        src.to_string(),
        src.replace('\n', "\r\n"),
        format!("\u{feff}{src}"),
        src.strip_suffix('\n').unwrap_or(src).to_string(),
    ]
}

const ITEM: &str = "<!-- stay:itemID01 subhash=sha256:000000000000 -->";

/// A position handle for a direct item of the lists before any heading.
fn place(index: i64) -> Selector {
    serde_json::from_value(
        serde_json::json!({"kind": "position", "heading_path": null, "index": index}),
    )
    .unwrap()
}

fn named(id: &str) -> Selector {
    Selector::Id { id: id.into() }
}

/// The op under the current guard of list `list`.
fn stamp_op(src: &str, list: usize, select: Selector) -> Op {
    let doc = Document::parse(src).unwrap();
    let guard = doc.target_revision(Target::Block(doc.lists[list].block));
    Op::StampList { select, guard }
}

fn stamp_list(src: &str, list: usize, select: Selector) -> Result<Outcome, Diagnostic> {
    run(src, stamp_op(src, list, select))
}

const LISTS: &[&str] = &[
    "- One.\n- Two.\n",
    "- One.\n\n- Two.\n\nText.\n",
    "1. One.\n2. Two.\n\n\n- Other.\n",
    "- One.\n  - In.\n\n    More.\n- Two.\n\n  ```\n  code\n\n  ```\n\nText.\n",
    "- [ ] One.\nlazy\n- [x] Two.\n# Head\n",
    "  * One.\n  * Two.\n***\n",
    "- One.\n- Two.\n<!-- stay:strayID1 subhash=sha256:000000000000 -->\n",
];

#[test]
fn a_list_gets_the_marker_stamp_would_give_it_at_the_same_place() {
    for src in LISTS.iter().flat_map(|src| spellings(src)) {
        let out = stamp_list(&src, 0, place(1)).unwrap();
        let op = &out.ops[0];
        let id = op.id.clone().unwrap();
        let after = Document::parse(&out.candidate).unwrap();
        let [minted] = op.minted.as_slice() else {
            panic!("{src:?}: {:?}", op.minted)
        };
        assert_eq!(
            (&minted.id, minted.kind.as_str(), minted.line),
            (&id, "list", 1)
        );
        let unit = Target::Block(after.lists[0].block);
        assert_eq!(after.ids[&id], [unit], "{src:?}");
        assert_eq!(op.revision, Some(after.target_revision(unit)));
        // The source with one line added after the list, its digest current.
        let end = Document::parse(&src).unwrap().blocks[0].span.end;
        let nl = if src.contains("\r\n") { "\r\n" } else { "\n" };
        let (_, stored) = after.marker_evidence(0).unwrap();
        let line = format!("{nl}<!-- stay:{id} hash=sha256:{} -->", stored.unwrap());
        assert_eq!(
            out.candidate,
            format!("{}{line}{}", &src[..end], &src[end..])
        );
        assert!(out.evidence.is_empty());
        assert!(op.refused.is_empty() && op.dropped.is_empty());

        // `stamp` gives the items stays too; without those the files agree.
        let guard = Document::parse(&src).unwrap().revision();
        let stamped = run(
            &src,
            Op::Stamp {
                select: Selector::Document,
                guard,
                collection: None,
                checkbox_only: false,
                collection_guard: None,
            },
        )
        .unwrap();
        let mut text = stamped.candidate;
        let mut want = out.candidate.clone();
        for m in &stamped.ops[0].minted {
            let start = text.find(&format!("<!-- stay:{} ", m.id)).unwrap();
            let end = start + text[start..].find("-->").unwrap() + 3;
            if m.kind == "item" {
                text.replace_range(start - 1..end, "");
            } else if m.kind == "list" && m.line == 1 {
                want = want.replace(&id, &m.id);
            } else {
                text.replace_range(start - nl.len()..end, "");
            }
        }
        assert_eq!(zeroed(&text), zeroed(&want));
    }
}

#[test]
fn a_fully_stamped_list_gets_only_its_container() {
    let own = |n: usize| format!("<!-- stay:itemID0{n} subhash=sha256:000000000000 -->");
    let src = format!("- One. {}\n- Two. {}\n", own(1), own(2));
    let out = stamp_list(&src, 0, named("itemID02")).unwrap();
    assert!(out.candidate.starts_with(&src));
    let again = run(
        &out.candidate,
        stamp_op(&out.candidate, 0, named("itemID02")),
    )
    .map(|o| o.candidate)
    .unwrap_err();
    assert_eq!(again.code, ErrorCode::AlreadyExists);
    assert_eq!(again.id, out.ops[0].id);
    // A stay `stamp` leaves to `adopt_stay` is the item's, not the list's.
    let hand = src.replace(&own(1), "<!-- stay:handID01 -->");
    assert!(stamp_list(&hand, 0, place(0)).is_ok());
}

#[test]
fn a_list_some_stay_names_is_refused_with_that_stay() {
    for src in [
        format!("- One. {ITEM}\n<!-- stay:listID01 -->\n"),
        format!("- One. {ITEM}\n\n<!-- stay:listID01 hash=sha256:000000000000 -->\n"),
        format!("- One. <!-- stay:listID01 --> {ITEM}\n"),
        format!("- One. {ITEM}\n  - In. <!-- stay:listID01 -->\n"),
        "- One.\n  - In. <!-- stay:listID01 -->\n".to_string(),
        "- One. <!-- stay:listID01 hash=sha256:000000000000 -->\n".to_string(),
        // The item's bare marker is adoptable; the list's own repeats its id.
        "- One. <!-- stay:listID01 -->\n- Two.\n<!-- stay:listID01 hash=sha256:000000000000 -->\n"
            .to_string(),
    ] {
        let e = stamp_list(&src, 0, place(0))
            .map(|o| o.candidate)
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::AlreadyExists, "{src:?}: {e:?}");
        assert_eq!(e.id.as_deref(), Some("listID01"), "{src:?}");
    }
}

const STALE: &str = "rivet:v1:list:00000000000000000000000000000000";

/// `stamp` goes by the same rule, so it mints no second container there either.
#[test]
fn stamp_counts_a_container_that_repeats_an_adoptable_id() {
    let src = "- One. <!-- stay:listID01 -->\n- Two.\n\
               <!-- stay:listID01 hash=sha256:000000000000 -->\n";
    let op = Op::Stamp {
        select: Selector::Document,
        guard: Document::parse(src).unwrap().revision(),
        collection: None,
        checkbox_only: false,
        collection_guard: None,
    };
    let out = run(src, op).unwrap();
    let kinds: Vec<&str> = out.ops[0].minted.iter().map(|m| m.kind.as_str()).collect();
    assert_eq!(kinds, ["item"], "{}", out.candidate);
}

#[test]
fn stamp_list_takes_only_an_item_and_only_its_lists_guard() {
    let src = format!("- One. {ITEM}\n- Two.\n\nText. <!-- stay:textID01 -->\n");
    let refused = |select: Selector| {
        let op = stamp_op(&src, 0, select);
        let early = op.check_selectors().err().map(|e| e.code);
        (early, run(&src, op).map(|o| o.candidate).unwrap_err().code)
    };
    use ErrorCode::*;
    assert_eq!(refused(named("textID01")), (None, InvalidRequest));
    assert_eq!(refused(named("absentID")), (None, MissingSelector));
    assert_eq!(
        refused(Selector::Document),
        (Some(InvalidRequest), InvalidRequest)
    );
    let path = Selector::HeadingPath {
        path: vec!["T".into()],
    };
    assert_eq!(refused(path).0, Some(InvalidRequest));
    let doc = Document::parse(&src).unwrap();
    for guard in [
        doc.revision(),
        doc.target_revision(Target::Item { list: 0, item: 0 }),
        STALE.into(),
    ] {
        let select = named("itemID01");
        let op = Op::StampList { select, guard };
        let e = run(&src, op).map(|o| o.candidate).unwrap_err();
        assert_eq!(e.code, GuardConflict);
        assert_eq!(e.current, Some(doc.target_revision(Target::Block(0))));
    }
    // A position may name another list by now, so its conflict has no guard.
    let select = place(1);
    let op = Op::StampList {
        select,
        guard: STALE.into(),
    };
    let e = run(&src, op).map(|o| o.candidate).unwrap_err();
    assert_eq!((e.code, e.current), (GuardConflict, None));
    assert!(
        e.message.starts_with("the list at this position"),
        "{}",
        e.message
    );
}

#[test]
fn no_batch_leaves_a_list_two_container_stays() {
    let src = "- One.\n- Two.\n";
    let doc = Document::parse(src).unwrap();
    let list = || stamp_op(src, 0, place(0));
    let stamp = || Op::Stamp {
        select: Selector::Document,
        guard: doc.revision(),
        collection: None,
        checkbox_only: false,
        collection_guard: None,
    };
    for ops in [[list(), list()], [list(), stamp()], [stamp(), list()]] {
        let mut planner = Planner::new(&doc);
        let changes = ops
            .iter()
            .map(|op| planner.structural(op).unwrap())
            .collect();
        let e = edit::plan(&doc, changes).map(|o| o.candidate).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidRequest, "{e:?}");
    }
}
