//! Marker repair: `drop_stay` removes one stay that names nothing or duplicates
//! another, and `stamp_list` adds the one a list lacks, with no other byte, marker
//! or structure changed.
#[allow(dead_code)] // Only the random source is used here.
#[path = "../../test-support/mod.rs"]
mod test_support;
use markrivet_core::document::{Attach, Target};
use markrivet_core::edit::{self, Op, Outcome, Planner};
use markrivet_core::{Diagnostic, Document, ErrorCode, Selector, markers};
use std::collections::BTreeSet;
use test_support::Rng;

fn run(src: &str, op: Op) -> Result<Outcome, Diagnostic> {
    let doc = Document::parse(src).unwrap();
    let change = Planner::new(&doc).structural(&op)?;
    edit::plan(&doc, vec![change])
}

fn drop_stay(src: &str, id: &str) -> Result<Outcome, Diagnostic> {
    let guard = Document::parse(src).unwrap().revision();
    run(
        src,
        Op::DropStay {
            id: id.into(),
            guard,
        },
    )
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

fn refusal(src: &str, id: &str) -> Diagnostic {
    drop_stay(src, id).map(|o| o.candidate).unwrap_err()
}

/// Every live marker's id and what it is attached to, in order.
fn attached(src: &str) -> Vec<(Option<String>, Attach)> {
    let doc = Document::parse(src).unwrap();
    doc.markers
        .iter()
        .map(|m| (m.lexical.id.clone(), m.attach))
        .collect()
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

/// Each accepted row: what it shows, the document with the cut in `[[` `]]`, and
/// the stay the result names.
const ACCEPTED: &[(&str, &str, Option<&str>)] = &[
    (
        "an orphan on the body's first line",
        "[[<!-- stay:dropID01 -->\n]]\n# T\n\nText.\n",
        None,
    ),
    (
        "an orphan under frontmatter",
        "---\na: b\n---\n[[<!-- stay:dropID01 hash=sha256:000000000000 -->\n]]\n# T\n",
        None,
    ),
    (
        "an orphan below a blank line",
        "---\na: b\n---\n[[\n<!-- stay:dropID01 -->]]\n\n# T\n",
        None,
    ),
    (
        "a subhash marker on a line of its own",
        "Para.\n[[\n<!-- stay:dropID01 subhash=sha256:000000000000 -->]]\n\nMore.\n",
        None,
    ),
    (
        "a section's second stay",
        "# T\n<!-- stay:keepID01 hash=sha256:000000000000 -->[[\n\
         <!-- stay:dropID01 hash=sha256:000000000000 -->]]\n\nText.\n",
        Some("keepID01"),
    ),
    (
        "a section's first stay",
        "# T[[\n<!-- stay:dropID01 hash=sha256:000000000000 -->]]\n\
         <!-- stay:keepID01 hash=sha256:000000000000 -->\n\nText.\n",
        Some("keepID01"),
    ),
    (
        "beside a stay its own heading repeats",
        "# T {#keepID01}\n<!-- stay:keepID01 hash=sha256:000000000000 -->[[\n\
         <!-- stay:dropID01 hash=sha256:000000000000 -->]]\n\nText.\n",
        Some("keepID01"),
    ),
    (
        "a paragraph's second stay, bare",
        "# T\n\nText. <!-- stay:keepID01 hash=sha256:000000000000 -->[[ <!-- stay:dropID01 -->]]\n\
         \nMore.\n",
        Some("keepID01"),
    ),
    (
        "the first of two stays on a line",
        "# T\n[[<!-- stay:dropID01 hash=sha256:000000000000 --> ]]\
         <!-- stay:keepID01 hash=sha256:000000000000 -->\n\nText.\n",
        Some("keepID01"),
    ),
    (
        "an item's second child stay",
        "- One.[[ <!-- stay:dropID01 subhash=sha256:000000000000 -->]] \
         <!-- stay:keepID01 subhash=sha256:000000000000 -->\n- Two.\n",
        Some("keepID01"),
    ),
    (
        "a list's second container stay",
        "- One.\n- Two.\n<!-- stay:keepID01 hash=sha256:000000000000 -->[[\n\
         <!-- stay:dropID01 hash=sha256:000000000000 -->]]\n\nText.\n",
        Some("keepID01"),
    ),
    (
        "a bare marker beside the item's own",
        "- One.[[ <!-- stay:dropID01 -->]]\n  And more. \
         <!-- stay:keepID01 subhash=sha256:000000000000 -->\n- Two.\n\
         <!-- stay:listID01 hash=sha256:000000000000 -->\n",
        Some("keepID01"),
    ),
    (
        "a bare marker on its own line in an item",
        "- One. <!-- stay:keepID01 subhash=sha256:000000000000 -->[[\n  <!-- stay:dropID01 -->]]\n\
         - Two.\n",
        Some("keepID01"),
    ),
    (
        "a bare marker in a nested item",
        "- One. <!-- stay:keepID01 subhash=sha256:000000000000 -->\n  - In.[[ <!-- stay:dropID01 -->]]\n\
         - Two.\n",
        Some("keepID01"),
    ),
    (
        "a list's stay that strayed into an item",
        "- One.[[ <!-- stay:dropID01 hash=sha256:000000000000 -->]] \
         <!-- stay:itemID01 subhash=sha256:000000000000 -->\n- Two.\n\
         <!-- stay:keepID01 hash=sha256:000000000000 -->\n",
        Some("keepID01"),
    ),
];

#[test]
fn a_drop_removes_exactly_the_marker_and_its_space() {
    for (what, marked, keeps) in ACCEPTED {
        for marked in spellings(marked) {
            let src = marked.replace("[[", "").replace("]]", "");
            let (head, rest) = marked.split_once("[[").unwrap();
            let (cut, tail) = rest.split_once("]]").unwrap();
            assert!(cut.contains("stay:dropID01"), "{what}");
            let out =
                drop_stay(&src, "dropID01").unwrap_or_else(|e| panic!("{what}: {src:?}: {e:?}"));
            // No digest is rewritten, a stale one included.
            assert_eq!(out.candidate, format!("{head}{tail}"), "{what}");
            assert!(out.evidence.is_empty(), "{what}");
            let mut want = attached(&src);
            want.retain(|(id, _)| id.as_deref() != Some("dropID01"));
            assert_eq!(attached(&out.candidate), want, "{what}");
            let op = &out.ops[0];
            assert_eq!(op.dropped, ["dropID01"], "{what}");
            assert_eq!(op.id.as_deref(), *keeps, "{what}");
            let after = Document::parse(&out.candidate).unwrap();
            let revision = keeps.map(|id| after.target_revision(after.ids[id][0]));
            assert_eq!(op.revision, revision, "{what}");
        }
    }
}

const ITEM: &str = "<!-- stay:itemID01 subhash=sha256:000000000000 -->";
const DROP: &str = "<!-- stay:dropID01 -->";

#[test]
fn a_drop_that_would_lose_an_address_or_guess_is_refused() {
    use ErrorCode::*;
    let hashed = "<!-- stay:dropID01 hash=sha256:000000000000 -->";
    let child = "<!-- stay:dropID01 subhash=sha256:000000000000 -->";
    let cases: Vec<(&str, String, ErrorCode, &str)> = vec![
        (
            "no such id",
            "Text.\n".into(),
            MissingSelector,
            "no live stay",
        ),
        (
            "quoted in code only",
            format!("Text `{DROP}`.\n"),
            MissingSelector,
            "no live stay",
        ),
        (
            "carried twice",
            format!("One. {DROP}\n\nTwo. {hashed}\n"),
            DuplicateId,
            "outlive",
        ),
        (
            "its own heading claims it",
            format!("# T {{#dropID01}}\n{hashed}\n<!-- stay:keepID01 -->\n"),
            DuplicateId,
            "outlive",
        ),
        (
            "another heading claims it",
            format!("# T\n{hashed}\n<!-- stay:keepID01 -->\n\n# U {{#dropID01}}\n"),
            DuplicateId,
            "outlive",
        ),
        (
            "quoted elsewhere",
            format!("Quoted `{DROP}`.\n\n- One. {DROP} {ITEM}\n"),
            AmbiguousSelector,
            "more than once",
        ),
        (
            "other attributes",
            format!("- One. <!-- stay:dropID01 by=me --> {ITEM}\n"),
            UnsupportedSyntax,
            "attributes",
        ),
        (
            "a section's only stay",
            format!("# T\n{hashed}\n"),
            InvalidRequest,
            "the section at line 1",
        ),
        (
            "a paragraph's only stay",
            format!("# T\n\nText. {hashed}\n"),
            InvalidRequest,
            "the block at line 3",
        ),
        (
            "an item's only stay",
            format!("- One. {child}\n- Two. {ITEM}\n"),
            InvalidRequest,
            "the item at line 1",
        ),
        (
            "a list's only stay",
            format!("- One. {ITEM}\n{hashed}\n"),
            InvalidRequest,
            "the list at line 1",
        ),
        (
            "bare in an item with no stay",
            format!("- One. {DROP}\n- Two. {ITEM}\n"),
            InvalidRequest,
            "adopt_stay",
        ),
        (
            "bare in a nested item of an item with no stay",
            format!("- One.\n  - In. {DROP}\n"),
            InvalidRequest,
            "nested item",
        ),
        (
            "a list's stay in an item with no stay",
            format!("- One. {hashed}\n<!-- stay:listID01 hash=sha256:000000000000 -->\n"),
            InvalidRequest,
            "the item has no other stay",
        ),
        (
            "a list's only stay, in an item",
            format!("- One. {hashed} {ITEM}\n"),
            InvalidRequest,
            "the list has no other stay",
        ),
        (
            "a list's stay alone on its line in an item",
            format!("- One. {ITEM}\n  {hashed}\n<!-- stay:listID01 hash=sha256:000000000000 -->\n"),
            UnsupportedSyntax,
            "alone on a line",
        ),
        (
            "a child stay in a nested item",
            format!("- One. {ITEM}\n  - In. {child}\n"),
            UnsupportedSyntax,
            "another markstay reader",
        ),
        (
            "a row's stay in a table",
            format!("| a |\n| - |\n| b {child} |\n"),
            UnsupportedSyntax,
            "another markstay reader",
        ),
    ];
    for (what, src, code, says) in cases {
        for src in spellings(&src) {
            let e = refusal(&src, "dropID01");
            assert_eq!(e.code, code, "{what}: {src:?}: {e:?}");
            assert!(e.message.contains(says), "{what}: {}", e.message);
        }
    }
}

#[test]
fn a_stay_that_does_not_address_the_unit_alone_is_no_reason_to_drop_another() {
    let hashed = "<!-- stay:dropID01 hash=sha256:000000000000 -->";
    for (what, src) in [
        (
            "carried twice",
            format!("# T\n{hashed}\n<!-- stay:keepID01 -->\n\nText. <!-- stay:keepID01 -->\n"),
        ),
        (
            "disagrees with its own heading",
            format!("# T {{#otherID1}}\n{hashed}\n<!-- stay:keepID01 -->\n"),
        ),
        (
            "claimed by another heading",
            format!("# T\n{hashed}\n<!-- stay:keepID01 -->\n\n# U {{#keepID01}}\n"),
        ),
        (
            "a list's, typed bare into an item",
            format!("- One. <!-- stay:keepID01 --> {ITEM}\n{hashed}\n"),
        ),
        (
            "a list's, typed bare into a nested item",
            format!("- One. {ITEM}\n  - In. <!-- stay:keepID01 -->\n{hashed}\n"),
        ),
    ] {
        let e = refusal(&src, "dropID01");
        assert_eq!(e.code, ErrorCode::InvalidRequest, "{what}: {e:?}");
    }
}

#[test]
fn a_drop_that_changes_anything_else_is_refused() {
    let debris = "<!-- stay:dropID01 subhash=sha256:000000000000 -->";
    for (what, src) in [
        ("joins two paragraphs", format!("One.\n{debris}\nTwo.\n")),
        (
            "joins two paragraphs of an item",
            format!("- One.\n  {DROP}\n  Two. {ITEM}\n"),
        ),
        (
            "makes a paragraph a lazy continuation",
            format!("- One. {ITEM}\n{debris}\nText.\n"),
        ),
        ("joins two lists", format!("- One.\n{debris}\n- Two.\n")),
        (
            "tightens a list",
            format!("- One.\n- Two. {ITEM}\n\n  {DROP}\n\nText.\n"),
        ),
        // GitHub reads tables, strikes, bare links and footnotes; Rivet does not.
        (
            "makes a table, whose row loses its extra cell",
            format!(
                "| a | b | {DROP}\n| - | - |\n| c | d | never ship this |\n<!-- stay:keepID01 -->\n"
            ),
        ),
        // GFM counts the pipes of the kept stay's note as cell borders.
        (
            "makes a table, by the pipes in a kept stay's note",
            format!(
                "| a <!-- stay:keepID01 note=\"| |\" --> | b | {DROP}\n| - | - | - | - |\n| c | d | e | f | never ship this |\n"
            ),
        ),
        (
            "makes a table, beside backticks in a kept stay's note",
            format!(
                "| a <!-- stay:keepID01 note=\"`|` |\" --> | b | {DROP}\n| - | - | - | - |\n| c | d | e | f | never ship this |\n"
            ),
        ),
        (
            "makes a table, beside tildes in a kept stay's note",
            format!(
                "| a <!-- stay:keepID01 note=\"~~|~~ |\" --> | b | {DROP}\n| - | - | - | - |\n| c | d | e | f | never ship this |\n"
            ),
        ),
        (
            "unstrikes text on the next line",
            format!("~~{DROP}\n.x~~ <!-- stay:keepID01 -->\n"),
        ),
        (
            "makes a table under a footnote, for a reader without footnotes",
            format!(
                "[^n]: x y\n| a | b | {DROP}\n| - | - |\n| c | d | e |\n<!-- stay:keepID01 -->\n\n[^n]\n"
            ),
        ),
        // The item's text starts further left once its first line is bare, and the
        // spaces that no longer indent it show in the code.
        (
            "indents the code of an item in a quote",
            format!("> -   {DROP}\n>           code\n\n<!-- stay:keepID01 -->\n"),
        ),
        // What GitHub adds to GFM: anchors and alerts.
        (
            "moves a heading's anchor",
            format!("# T {DROP}\n<!-- stay:keepID01 -->\n"),
        ),
        (
            "makes a quote an alert",
            format!("> [!NOTE] {DROP}\n> x <!-- stay:keepID01 -->\n"),
        ),
        (
            "ends a heading at its closing hashes",
            format!("# T # {DROP}\n<!-- stay:keepID01 -->\n"),
        ),
        (
            "gives a heading an id",
            format!("# T {{#otherID1}} {DROP}\n<!-- stay:keepID01 -->\n"),
        ),
        (
            "starts frontmatter",
            format!("{debris}\n").replace(debris, "<!-- stay:dropID01 -->") + "---\na: b\n---\n",
        ),
        (
            "makes text code",
            format!("Text.\n\n{debris}\n    code\n").replace("Text.\n\n", "- One.\n\n"),
        ),
    ] {
        let result = drop_stay(&src, "dropID01").map(|o| o.candidate);
        let e = result.expect_err(what);
        assert_eq!(e.code, ErrorCode::InvalidContent, "{what}: {e:?}");
    }
}

/// Dropping one of these would put text beside text: two words, code spans or
/// strikes join, or GitHub reads the pair as a mention, an issue or an emoji.
#[test]
fn a_marker_with_text_after_it_on_its_line_is_refused() {
    let keep = "<!-- stay:keepID01 -->";
    for src in [
        format!("One. {DROP} More. {keep}\n"),
        format!("- one {DROP}two {ITEM}\n"),
        format!("- `a`{DROP}`b` {ITEM}\n"),
        format!("a{DROP}~~.x~~ {keep}\n"),
        format!("a&nbsp;{DROP} b {keep}\n"),
        format!("a\u{a0}{DROP} b {keep}\n"),
        format!("@{DROP}name {keep}\n"),
        format!("#{DROP}12 {keep}\n"),
        format!(":{DROP}bug: {keep}\n"),
        format!("a {DROP} \u{a0}\n{keep}\n"),
        format!("a {DROP} \\\n{keep}\n"),
        format!("a {DROP} {keep} b\n"),
        format!("a {DROP} <!-- a note --> {keep}\n"),
        format!("| a | b |\n| - | - |\n| c {DROP} | d {keep} |\n"),
        // The backticks part at the pipe for GitHub, which reads the marker as code.
        format!("| a | b |\n| - | - |\n| x ` | y ` {DROP} ` {keep} |\n"),
    ] {
        let e = refusal(&src, "dropID01");
        assert_eq!(e.code, ErrorCode::UnsupportedSyntax, "{src:?}: {e:?}");
        assert!(e.message.contains("text follows"), "{src:?}: {}", e.message);
    }
}

/// Every place outside raw HTML where a reader sees a marker, or a digest in one, as
/// text. A drop there is refused, or leaves the bytes it shows alone.
#[test]
fn a_marker_a_reader_sees_as_text_is_neither_dropped_nor_rewritten() {
    use ErrorCode::*;
    let digest = "sha256:000000000000";
    let keep = "<!-- stay:keepID01 -->";
    let page = "the page read as";
    for (what, src, code, says) in [
        (
            "the marker, in an image's alt text",
            format!("![a {DROP}\nb](m.png) {keep}\n"),
            InvalidContent,
            page,
        ),
        (
            "the marker, in the alt text of a linked reference image",
            format!("[![a {DROP}\n*b*][r]](/u) {keep}\n\n[r]: m.png\n"),
            InvalidContent,
            page,
        ),
        (
            "a kept digest in alt text, a space lost before it",
            format!("One.  {DROP} More. ![<!-- stay:keepID01 hash={digest} -->](m.png)\n"),
            UnsupportedSyntax,
            "text follows",
        ),
        (
            "a kept digest in alt text, a line lost after it",
            format!("- One. ![{ITEM}](m.png)\n\n  {DROP}\n\n  Two.\n"),
            InvalidContent,
            "the digest of a unit that keeps its stay",
        ),
        (
            "the marker, in a link's title",
            format!("[a](/u \"x {DROP}\") {keep}\n"),
            MissingSelector,
            "no live stay",
        ),
        (
            "the marker, in an image's title",
            format!("![a](/u \"x {DROP}\") {keep}\n"),
            MissingSelector,
            "no live stay",
        ),
        (
            "the marker, in a definition's title",
            format!("[a] {keep}\n\n[a]: /u \"x {DROP}\"\n"),
            MissingSelector,
            "no live stay",
        ),
        (
            "the marker, in the frontmatter",
            format!("---\na: \"{DROP}\"\n---\n\nText. {keep}\n"),
            MissingSelector,
            "no live stay",
        ),
        (
            "the marker, in the frontmatter too",
            format!("---\na: \"{DROP}\"\n---\n\nText. {keep} {DROP}\n"),
            AmbiguousSelector,
            "more than once",
        ),
        (
            "the marker, in maths",
            format!("$$\nx {DROP}\ny {keep}\n$$\n"),
            InvalidContent,
            "as GitHub shows it",
        ),
        (
            "the marker, in maths on a line of text",
            format!("a $x {DROP}\ny$ {keep}\n"),
            InvalidContent,
            "as GitHub shows it",
        ),
        (
            // The pipe in its note parts the cell, so it is no comment for GitHub.
            "a kept marker in a table cell, a space lost before it",
            format!("| a | b |\n| - | - |\n| c![{DROP} {keep}<!-- stay:noteID01 note=\"|\" -->\n"),
            InvalidContent,
            "as GitHub shows it",
        ),
        (
            "the marker, in the text of a reference",
            format!("[a {DROP}\nb] {keep}\n\n[a b]: /u\n"),
            InvalidContent,
            page,
        ),
    ] {
        for src in spellings(&src) {
            let e = refusal(&src, "dropID01");
            assert_eq!(e.code, code, "{what}: {src:?}: {e:?}");
            assert!(e.message.contains(says), "{what}: {}", e.message);
        }
    }
    let hashed = format!("<!-- stay:keepID01 hash={digest} -->");
    for shown in [
        format!("![{hashed}](m.png)"),
        format!("[a](/u '{hashed}') {ITEM}"),
        format!("`{hashed}`"),
        format!("$x {hashed}$"),
        format!("| {hashed} |\n  | - |"),
    ] {
        let item = "<!-- stay:itemID02 subhash=sha256:000000000000 -->";
        let src = format!("---\na: \"{hashed}\"\n---\n\n- One. {shown}\n- Two. {DROP} {item}\n");
        let out = drop_stay(&src, "dropID01").unwrap_or_else(|e| panic!("{src:?}: {e:?}"));
        assert_eq!(out.candidate, src.replace(&format!(" {DROP}"), ""));
    }
}

/// A line that holds only the marker can also hold two parts of a unit apart. The
/// unit's digest then moves, and a digest is text wherever its marker is shown.
#[test]
fn a_drop_that_moves_a_kept_units_digest_is_refused() {
    let list = "<!-- stay:listID01 hash=sha256:000000000000 -->";
    for src in [
        format!("- One.\n\n  {DROP}\n\n  Two. {ITEM}\n{list}\n"),
        format!("- One. {ITEM}\n  {DROP}\n  - In.\n{list}\n"),
    ] {
        let e = refusal(&src, "dropID01");
        assert_eq!(e.code, ErrorCode::InvalidContent, "{src:?}: {e:?}");
        assert!(e.message.contains("the digest"), "{src:?}: {}", e.message);
    }
}

/// Raw HTML can hold the marker in a tag, show the spaces a page collapses or hide
/// the text that follows, from anywhere in the file.
#[test]
fn a_file_with_raw_html_takes_no_drop() {
    let keep = "<!-- stay:keepID01 -->";
    for (line, src) in [
        (3, format!("\n\nA <b>word</b>.\n\n- One. {DROP} {ITEM}\n")),
        (3, format!("- One. {DROP} {ITEM}\n\n<div>\nText.\n</div>\n")),
        (
            5,
            format!("---\na: b\n---\n\nSee item:<id>. {DROP} {keep}\n"),
        ),
        (1, format!("<pre>\na\n{DROP}\nb\n{keep}\n</pre>\n")),
        (1, format!("<div><PRE class=x>\n\na {DROP} b {keep}\n")),
        (
            1,
            format!("<div><pre title=\"</pre>\">\na {DROP} b\n{keep}\n</pre></div>\n"),
        ),
        (
            1,
            format!("<div style=\"white-space: pre\">\na {DROP} b\n{keep}\n</div>\n"),
        ),
        (1, format!("<textarea>\na {DROP}\n{keep}\n</textarea>\n")),
        // The marker's `>` closes the tag or instruction around it.
        (1, format!("<div title=a{DROP}\nb\n{keep}\n</div>\n")),
        (1, format!("<?x\na {DROP}\nb\n{keep}\n?>\n")),
        (
            1,
            format!("<div>\n<input value=\"a{DROP}\">\n{keep}\n</div>\n"),
        ),
        // The parser ends this block at its first line, the browser does not.
        (
            1,
            format!("<!-- one --> <!-- two\nlines -->\n\na {DROP} {keep}\n"),
        ),
        // The parser puts this tag two lines early, after the definitions.
        (
            4,
            format!("[r]: /u\n[s]: /v\nx\n<i> y\n\na {DROP} {keep}\n"),
        ),
        // A tag broken over a quote's lines.
        (
            2,
            format!("> a\n> x <i\n> class=x>\n\n- One. {DROP} {ITEM}\n"),
        ),
        // Frontmatter, which a reader without support for it sees as Markdown.
        (2, format!("---\nx: <textarea>\n---\na {DROP} b {keep}\n")),
        // Read with its frontmatter the body is code; on its own it is not.
        (
            5,
            format!("---\nx: |\n  ```\n---\n<b>a</b> {DROP} {keep}\n"),
        ),
        // In a code span as Rivet reads it, in a table cell as GitHub does.
        (
            3,
            format!("| a | b |\n| - | - |\n| `x | <pre> ` |\n\na {DROP} b {keep}\n"),
        ),
        (
            3,
            format!("| a | b |\n| - | - |\n| `x | <textarea> ` |\n\na {DROP} b {keep}\n"),
        ),
        // Comments a browser ends before the parser does.
        (1, format!("<!--> <pre> -->\n\na {DROP} b {keep}\n")),
        (1, format!("<!---> <pre> -->\n\na {DROP} b {keep}\n")),
        (1, format!("<!-- x --!> <pre> -->\n\na {DROP} b {keep}\n")),
        (
            1,
            format!("x <!-- x --!> <pre> --> y\n\na {DROP} b {keep}\n"),
        ),
        (3, format!("a {DROP} b {keep}\n\n<!-- never closed\n")),
        (1, format!("- {DROP} One.\n\n  Two. {ITEM}\n")),
    ] {
        let e = refusal(&src, "dropID01");
        assert_eq!(e.code, ErrorCode::UnsupportedSyntax, "{src:?}: {e:?}");
        let says = format!("raw HTML at line {line} (");
        assert!(e.message.contains(&says), "{src:?}: {}", e.message);
        assert!(e.message.contains("backticks"), "{}", e.message);
    }
}

/// The sweep's page keeps what a code block shows and collapses the rest.
#[test]
fn the_page_the_sweep_compares_keeps_the_spaces_a_reader_sees() {
    for reader in READERS {
        let see = |src: &str| seen(src, reader);
        assert_ne!(see("```\nText\nword\n```\n"), see("```\nText word\n```\n"));
        assert_ne!(see("    a  b\n"), see("    a b\n"));
        assert_ne!(see("a b\n"), see("ab\n"));
        assert_eq!(see("a  b\nc\n"), see("a b c\n"));
        assert_eq!(
            see("a <!-- x -->\n\n```\nb\n```\n"),
            see("a\n\n```\nb\n```\n")
        );
    }
}

/// A file that looks like plain Markdown may be refused for how GitHub reads it.
#[test]
fn a_refusal_names_the_reading_that_changes() {
    let keep = "<!-- stay:keepID01 -->";
    for (src, reading) in [
        (
            format!("![a {DROP}\nb](m.png) {keep}\n"),
            "the page read as CommonMark",
        ),
        (
            format!("| a | b | {DROP}\n| - | - |\n{keep}\n"),
            "the page read as GitHub shows it",
        ),
        (
            format!("[^n]: x y\n| a | b | {DROP}\n| - | - |\n| c | d |\n{keep}\n\n[^n]\n"),
            "the page read as GitHub Flavored Markdown without GitHub's additions",
        ),
        (
            format!("a {DROP} {keep} <i>\n"),
            "the page read as CommonMark holds raw HTML at line 1",
        ),
        (
            format!("| a | b |\n| - | - |\n| `x | <i> ` |\n\na {DROP} {keep}\n"),
            "the page read as GitHub shows it holds raw HTML at line 3",
        ),
    ] {
        let message = refusal(&src, "dropID01").message;
        assert!(message.contains(reading), "{src:?}: {message}");
    }
}

#[test]
fn comments_and_quoted_tags_are_no_raw_html() {
    for beside in [
        "<!-- a note, with <b> and -- in it -->",
        "<!-- one --> <!-- two -->\n\n<!-- over\n\nlines -->",
        "Text <!-- a note --> and `<id>`.",
        "```\n<pre>\n```",
        "\\<id> and &lt;id&gt; and <https://example.com>",
    ] {
        let src = format!("{beside}\n\n- One. {DROP} {ITEM}\n");
        let out = drop_stay(&src, "dropID01").unwrap();
        assert_eq!(out.candidate, src.replace(&format!(" {DROP}"), ""));
    }
}

#[test]
fn a_stale_guard_is_refused_before_the_stay_is_looked_up() {
    let src = format!("- One. {DROP} {ITEM}\n");
    let guard = Document::parse("other\n").unwrap().revision();
    for id in ["dropID01", "absentID"] {
        let op = Op::DropStay {
            id: id.into(),
            guard: guard.clone(),
        };
        let e = run(&src, op).map(|o| o.candidate).unwrap_err();
        assert_eq!(e.code, ErrorCode::GuardConflict);
    }
}

fn live_ids(doc: &Document) -> BTreeSet<String> {
    doc.markers
        .iter()
        .filter_map(|m| m.lexical.id.clone())
        .collect()
}

/// A few blocks with markers of every kind strewn among them, and the tables,
/// strikes, bare links, footnotes, alerts and maths that only a GitHub reader sees.
fn strewn(rng: &mut Rng) -> String {
    const TEXT: &[&str] = &[
        "Text",
        "`a`",
        "``",
        "`",
        "*b*",
        "**",
        "word",
        "\\",
        "{#anchor01}",
        "&amp;",
        "[l](/u)",
        "~~",
        "~~",
        "~~.x~~",
        "~",
        "|",
        "|",
        "https://example.com/a",
        "www.example.com",
        "[^n]",
        "a@example.com",
        "&nbsp;",
        "![",
        "](/i.png)",
        "$",
        "$$",
    ];
    const LEAD: &[&str] = &[
        "",
        "",
        "",
        "# ",
        "## ",
        "- ",
        "- ",
        "- ",
        "- [ ] ",
        "  ",
        "  ",
        "  - ",
        "1. ",
        "> ",
        "    ",
        "| ",
        "```",
        "===",
        "[^n]: ",
        "~~",
        "> [!NOTE]",
        "> -   ",
        ">           ",
        "          ",
        "$$",
    ];
    let mut minted = 0;
    let mut out = String::new();
    for _ in 0..2 + rng.below(9) {
        match rng.below(8) {
            0 => {}
            1 => out.push_str(&marker(rng, &mut minted)),
            2 => {
                out.push_str("  ");
                out.push_str(&marker(rng, &mut minted));
            }
            3 => {
                // A table, or not, by whether its header has two cells.
                let lead = ["", "> ", "[^n]: ", "  "][rng.below(4)];
                let next = ["", "> ", "    ", "  "][rng.below(4)];
                for (n, row) in ["a | b", "- | -", "c | d | e", "`x | y` | z"]
                    .iter()
                    .enumerate()
                {
                    if n == 3 && rng.below(2) == 0 {
                        break;
                    }
                    out.push_str(if n == 0 { lead } else { next });
                    out.push_str(&format!("| {row} |"));
                    if n != 1 && rng.below(3) == 0 {
                        out.push(' ');
                        out.push_str(&marker(rng, &mut minted));
                    }
                    out.push('\n');
                }
                continue;
            }
            _ => {
                out.push_str(LEAD[rng.below(LEAD.len())]);
                for _ in 0..1 + rng.below(5) {
                    if rng.below(3) == 0 {
                        out.push_str(&marker(rng, &mut minted));
                    } else if rng.below(8) == 0 {
                        // A comment in an image's text shows as text.
                        let (a, b) = (rng.below(2), rng.below(3));
                        out.push_str(["![", "![x "][a]);
                        out.push_str(&marker(rng, &mut minted));
                        out.push_str(["](/i.png)", " y](/i.png)", "\ny](/i.png)"][b]);
                    } else if rng.below(60) == 0 {
                        // Raw HTML takes the whole document out, so it is rare.
                        out.push_str("<i>");
                    } else {
                        out.push_str(TEXT[rng.below(TEXT.len())]);
                    }
                    if rng.below(4) != 0 {
                        out.push(' ');
                    }
                }
            }
        }
        out.push('\n');
    }
    if rng.below(4) == 0 {
        out = out.replace('\n', "\r\n");
    }
    out
}

/// Who reads a page: Rivet, in the dialect it writes; GitHub, with all it adds; and
/// a reader of GFM's own specification, which has none of those additions.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Reader {
    Rivet,
    GitHub,
    Gfm,
}

const READERS: [Reader; 3] = [Reader::Rivet, Reader::GitHub, Reader::Gfm];

/// What a reader sees of `src`: the page with every comment gone and no space at
/// the edge of a block.
fn seen(src: &str, reader: Reader) -> String {
    let mut options = comrak::Options::default();
    options.extension.tasklist = true;
    options.render.r#unsafe = true;
    if reader != Reader::Rivet {
        options.extension.table = true;
        options.extension.strikethrough = true;
        options.extension.autolink = true;
    }
    if reader == Reader::GitHub {
        options.extension.footnotes = true;
        options.extension.alerts = true;
        options.extension.math_dollars = true;
        options.extension.math_code = true;
        options.extension.header_id_prefix = Some(String::new());
    }
    let arena = comrak::Arena::new();
    let root = comrak::parse_document(&arena, src, &options);
    let mut html = String::new();
    comrak::format_html(root, &options, &mut html).unwrap();
    while let Some(at) = html.find("<!--") {
        let end = at + html[at..].find("-->").unwrap() + 3;
        html.replace_range(at..end, "");
    }
    // Spaces inside `<pre>` show, so only those outside it collapse.
    let mut page = String::new();
    for (n, part) in html.split("<pre").enumerate() {
        let (pre, text) = match part.split_once("</pre>") {
            Some((pre, text)) if n > 0 => (pre, text),
            _ => ("", part),
        };
        if n > 0 {
            page.push_str(&format!("<pre{pre}</pre>"));
        }
        for (i, word) in text.split(|c: char| c.is_ascii_whitespace()).enumerate() {
            if i > 0 && !page.ends_with(' ') {
                page.push(' ');
            }
            page.push_str(word);
        }
    }
    let page = page.trim_ascii();
    const BLOCKS: &[&str] = &[
        "p",
        "li",
        "ul",
        "ol",
        "h1",
        "h2",
        "blockquote",
        "pre",
        "table",
        "thead",
        "tbody",
        "tr",
        "th",
        "td",
        "section",
        "div",
    ];
    let (mut out, mut rest) = (String::new(), page);
    while let Some((text, tail)) = rest.split_once('<') {
        out.push_str(text);
        let (tag, after) = tail.split_once('>').unwrap();
        let name = tag
            .trim_start_matches('/')
            .split([' ', '/'])
            .next()
            .unwrap();
        let block = BLOCKS.contains(&name);
        if block {
            out.truncate(out.trim_ascii_end().len());
        }
        out.push_str(&format!("<{tag}>"));
        rest = if block {
            after.trim_ascii_start()
        } else {
            after
        };
    }
    out + rest
}

fn marker(rng: &mut Rng, minted: &mut usize) -> String {
    // One in eight repeats the last id.
    if *minted == 0 || rng.below(8) != 0 {
        *minted += 1;
    }
    let id = format!("stayID{minted:02}");
    const NOTES: &[&str] = &["| |", "|", "`", "`|`", "~~", "~~ |", "a | `b` ~~c~~"];
    if rng.below(5) == 0 {
        let note = NOTES[rng.below(NOTES.len())];
        let digest = [
            "",
            " hash=sha256:000000000000",
            " subhash=sha256:000000000000",
        ];
        return format!("<!-- stay:{id}{} note=\"{note}\" -->", digest[rng.below(3)]);
    }
    match rng.below(5) {
        0 | 1 => format!("<!-- stay:{id} -->"),
        2 => format!("<!-- stay:{id} hash=sha256:000000000000 -->"),
        _ => format!("<!-- stay:{id} subhash=sha256:000000000000 -->"),
    }
}

/// How many documents the sweep below generates.
const SWEPT: u64 = 3_000;

/// Drop every live stay of the documents `seeds` generate, one at a time, and check
/// each accepted drop. The counts are of debris, duplicates, those of them markstay's
/// linter could judge, and refusals.
fn sweep(seeds: impl Iterator<Item = u64>) -> [usize; 4] {
    let [mut debris, mut duplicates, mut linted, mut refused] = [0; 4];
    for seed in seeds {
        let mut rng = Rng(seed.wrapping_mul(0xE703_7ED1_A0B4_28DB) | 1);
        let src = strewn(&mut rng);
        let Ok(doc) = Document::parse(&src) else {
            continue;
        };
        let ids = live_ids(&doc);
        for id in &ids {
            let out = match drop_stay(&src, id) {
                Ok(out) => out,
                Err(_) => {
                    refused += 1;
                    continue;
                }
            };
            let after = Document::parse(&out.candidate).unwrap();
            let mut left = ids.clone();
            left.remove(id);
            assert_eq!(live_ids(&after), left, "{src:?}: {id}");
            assert_eq!(after.markers.len() + 1, doc.markers.len(), "{src:?}: {id}");
            // One stretch of the source is gone: the marker and space beside it.
            let (a, b) = (src.as_bytes(), out.candidate.as_bytes());
            let head = a.iter().zip(b).take_while(|(x, y)| x == y).count();
            let lost = a.len() - b.len();
            let whole = |at: usize| {
                let cut = src.get(at..at + lost).unwrap_or("").trim_ascii();
                a[at + lost..] == b[at..]
                    && cut.starts_with(&format!("<!-- stay:{id} "))
                    && cut.find("-->") == Some(cut.len() - 3)
            };
            let from = head.saturating_sub(lost);
            assert!(
                (from..=head).any(whole),
                "{src:?}: {id} -> {:?}",
                out.candidate
            );
            for reader in READERS {
                assert_eq!(
                    seen(&out.candidate, reader),
                    seen(&src, reader),
                    "{src:?}: {id}, read as {reader:?}"
                );
            }
            if doc.ids[id] == [Target::Document] {
                debris += 1;
                continue;
            }
            duplicates += 1;
            let dropped = match doc.ids[id][0] {
                Target::Item { .. } => "DROPPED_CHILD_ID",
                _ => "DROPPED_ID",
            };
            // markstay's own linter reports the one drop, beside whatever it
            // says of the document as it was.
            let errors = |after: &str| -> Vec<_> {
                markstay::lint::lint_diff(&src, after)
                    .into_iter()
                    .filter(|f| f.level.as_str() == "error")
                    .map(|f| (f.code, f.id))
                    .collect()
            };
            // Its lexical segmenter finds other blocks in places (a fence left
            // open in an item runs on), so ask which ids it has at all. It also
            // counts a marker quoted in code, so there the id has not left.
            let quoted = markers::scan(&out.candidate)
                .unwrap()
                .iter()
                .any(|m| m.id.as_ref() == Some(id));
            if quoted || !errors("").contains(&(dropped, Some(id.clone()))) {
                continue;
            }
            linted += 1;
            let standing = errors(&src);
            let mut errors = errors(&out.candidate);
            errors.retain(|e| !standing.contains(e));
            assert_eq!(
                errors,
                [(dropped, Some(id.clone()))],
                "{src:?}: {id} -> {:?}",
                out.candidate
            );
        }
    }
    [debris, duplicates, linted, refused]
}

#[test]
fn every_accepted_drop_of_a_generated_document_loses_one_marker_and_no_text() {
    const THREADS: u64 = 4;
    let counts = std::thread::scope(|scope| {
        let parts: Vec<_> = (0..THREADS)
            .map(|n| scope.spawn(move || sweep((n..SWEPT).step_by(THREADS as usize))))
            .collect();
        parts.into_iter().fold([0; 4], |sum, part| {
            let part = part.join().unwrap();
            std::array::from_fn(|i| sum[i] + part[i])
        })
    });
    let [debris, duplicates, linted, refused] = counts;
    eprintln!(
        "dropped {debris} debris and {duplicates} duplicates ({linted} linted); refused {refused}"
    );
    assert!(debris >= 300 && linted >= 300 && refused >= 300);
}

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
