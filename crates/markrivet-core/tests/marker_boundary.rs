// Verify the dependency's actual boundary before adopting its runtime adapter.
use markrivet_core::fs::Project;
use markrivet_core::{Document, Request, execute};
use serde_json::{Value, json};

#[path = "../../test-support/mod.rs"]
mod test_support;

#[test]
fn child_markers_never_become_container_ids() {
    for source in [
        "- one <!-- stay:item subhash=sha256:abcdef123456 -->\n- two\n\n<!-- stay:list -->\n",
        "| Key | Value |\n| --- | --- |\n| a | b<!-- stay:row subhash=sha256:abcdef123456 --> |\n<!-- stay:table -->\n",
    ] {
        let markers = markstay::find_markers(source, 0);
        assert!(markers.iter().any(|m| m.has_subhash && !m.is_block_stay()));
        let anchors = markstay::build_anchors(source);
        assert!(anchors.iter().all(|a| a.id != "row"));
        assert!(anchors.iter().all(|a| a.id != "item"));
    }
}

#[test]
fn unknown_keys_and_invalid_child_evidence_survive_scanning() {
    let raw = "<!-- stay:row subhash=invalid future=\"a b\" -->";
    let markers = markstay::find_markers(raw, 0);
    assert_eq!(markers.len(), 1);
    assert_eq!(markers[0].raw, raw);
    assert!(markers[0].has_subhash);
    assert!(!markers[0].is_block_stay());
}

#[test]
fn one_line_stays_after_reference_definitions_are_read_or_located_refusals() {
    let reference = "[r]: /u\nText [r]. <!-- stay:Refdef01 -->\n";
    assert!(
        markstay::build_anchors(reference)
            .iter()
            .any(|a| a.id == "Refdef01")
    );
    let cases = [
        (
            "setext",
            "[r]: /u\nHeading <!-- stay:Refdef01 -->\n===\n",
            2,
        ),
        (
            "setext-title-decoy",
            "[r]: /u \"<!-- stay:Refdef01 -->\"\n123456789<!-- stay:Refdef01 -->\n===\n",
            2,
        ),
        (
            "setext-level-two",
            "[r]: /u \"<!-- stay:Refdef01 -->\"\n123456789<!-- stay:Refdef01 -->\n---\n",
            2,
        ),
        (
            "title-decoy-at-reported-position",
            "[r]: /u \"<!-- stay:Refdef01 -->\"\n123456789<!-- stay:Refdef01 -->\n",
            2,
        ),
        ("simple", "[r]: /u\nText [r]. <!-- stay:Refdef01 -->\n", 2),
        (
            "two-definitions",
            "[r]: /u\n[s]: /v\nText [s]. <!-- stay:Refdef01 -->\n",
            3,
        ),
        (
            "title",
            "[r]: /u\n  \"title\"\nText [r]. <!-- stay:Refdef01 -->\n",
            3,
        ),
        (
            "quote",
            "> [r]: /u\n> Text [r]. <!-- stay:Refdef01 -->\n",
            2,
        ),
        ("item", "- [r]: /u\n  Text [r]. <!-- stay:Refdef01 -->\n", 2),
        (
            "child",
            "- [r]: /u\n  Text [r]. <!-- stay:Refdef01 subhash=sha256:1234 -->\n",
            2,
        ),
        (
            "frontmatter",
            "\u{feff}---\r\nk: v\r\n---\r\n[r]: /u\r\nText [r]. <!-- stay:Refdef01 -->\r\n",
            5,
        ),
        (
            "no-final-newline",
            "[r]: /u\nText [r]. <!-- stay:Refdef01 -->",
            2,
        ),
        (
            "code-decoy",
            "`<!-- stay:Refdef01 -->`\n\n[r]: /u\nText [r]. <!-- stay:Refdef01 -->\n",
            4,
        ),
        (
            "inline-decoy",
            "[r]: /u\n`<!-- stay:Refdef01 -->` then <!-- stay:Refdef01 -->\n",
            2,
        ),
        (
            "malformed",
            "[r]: /u\nText [r]. <!-- stay:hash=sha256:1234 -->\n",
            2,
        ),
    ];
    for (name, source, line) in cases {
        // The pinned grammar reads the marker. Rivet's refusal is an explicit
        // tree-position limitation, not a different marker grammar.
        assert!(!markstay::find_markers(source, 0).is_empty(), "{name}");
        let error = refusal(name, source);
        assert_eq!(error["code"], "unsupported_syntax", "{name}: {error}");
        assert_eq!(error["path"], "a.md", "{name}: {error}");
        assert_eq!(error["line"], line, "{name}: {error}");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("inline position"),
            "{name}: {error}"
        );
    }
    for source in [
        "[r]: /u\n\nHeading <!-- stay:Refdef01 -->\n===\n",
        "[r]: /u\n\nText [r]. <!-- stay:Refdef01 -->\n",
        "[r]: /u\n`<!-- stay:Refdef01 -->`\n",
        "[r]: /u\nText <i title=\"<!-- stay:Refdef01 -->\">x</i>\n",
        "[r]: /u\nText <!-- ordinary comment -->\n",
        "[r]: /u\n\n```\n<!-- stay:Refdef01 -->\n```\n",
    ] {
        let doc = Document::parse(source).unwrap();
        let expected = usize::from(source.contains("\n\nText") || source.contains("\n\nHeading"));
        assert_eq!(doc.markers.len(), expected, "{source}");
    }
}

/// The refusal `map` gives for `source`, read from a file of its own.
fn refusal(name: &str, source: &str) -> Value {
    let dir = test_support::scratch(&format!("split-{name}"));
    std::fs::create_dir_all(dir.join(".rivet")).unwrap();
    std::fs::write(dir.join("a.md"), source).unwrap();
    let project = Project::discover(&dir).unwrap();
    let request: Request = serde_json::from_value(json!({"op": "map", "path": "a.md"})).unwrap();
    let response = execute(Some(&project), request);
    assert_eq!(response.exit, 2, "{name}: {}", response.body);
    response.body["error"].clone()
}

/// `source` is `before`, the broken comment `split` and `after`; with `joined`
/// in its place the marker is on one line. `line` and `column` are where the
/// broken comment opens.
struct Split {
    name: &'static str,
    before: &'static str,
    split: &'static str,
    joined: &'static str,
    after: &'static str,
    line: usize,
    column: usize,
}

impl Split {
    #[allow(clippy::too_many_arguments)]
    const fn new(
        name: &'static str,
        before: &'static str,
        split: &'static str,
        joined: &'static str,
        after: &'static str,
        line: usize,
        column: usize,
    ) -> Split {
        Split {
            name,
            before,
            split,
            joined,
            after,
            line,
            column,
        }
    }
}

const BLOCK: &str = "<!-- stay:Split001 -->";
const CLOSER: &str = "<!-- stay:Split001\n-->";
const CHILD: &str = "<!-- stay:Split001 subhash=sha256:abcd -->";
const CHILD_CLOSER: &str = "<!-- stay:Split001 subhash=sha256:abcd\n-->";

/// §4 allows no line break between a marker's tokens, so markstay reads each of
/// these as an ordinary comment and reports the edit that made it as a dropped
/// stay. Rivet refuses the file and says where.
#[test]
fn a_stay_marker_split_by_a_line_break_is_refused() {
    let cases = [
        Split::new("closer", "Para.\n", CLOSER, BLOCK, "\n", 2, 1),
        Split::new(
            "attributes",
            "Para.\n",
            "<!-- stay:Split001\nhash=sha256:abcd -->",
            "<!-- stay:Split001 hash=sha256:abcd -->",
            "\n",
            2,
            1,
        ),
        Split::new(
            "opener",
            "Para.\n",
            "<!--\nstay:Split001 -->",
            BLOCK,
            "\n",
            2,
            1,
        ),
        Split::new(
            "crlf",
            "Para.\r\n",
            "<!-- stay:Split001\r\n-->",
            BLOCK,
            "\r\n",
            2,
            1,
        ),
        Split::new(
            "item",
            "- [ ] one\n  more ",
            "<!-- stay:Split001 subhash=sha256:abcd\n  -->",
            CHILD,
            "\n",
            2,
            8,
        ),
        Split::new("lazy", "- one ", CHILD_CLOSER, CHILD, "\n", 1, 7),
        Split::new(
            "quote-inline",
            "> text ",
            "<!-- stay:Split001\n> -->",
            BLOCK,
            "\n",
            1,
            8,
        ),
        Split::new(
            "quote-block",
            "> Para.\n>\n> ",
            "<!-- stay:Split001\n> -->",
            BLOCK,
            "\n",
            3,
            3,
        ),
        Split::new(
            "in-a-comment",
            "Para.\n<!-- note ",
            CLOSER,
            BLOCK,
            "\n",
            2,
            11,
        ),
        Split::new(
            "frontmatter",
            "---\nk: v\n---\nPara.\n",
            CLOSER,
            BLOCK,
            "\n",
            5,
            1,
        ),
        // The parser reports inline positions a line early after a link
        // reference definition, so neither they nor the first matching text
        // say where the live comment is.
        Split::new("refdef", "[r]: /u\nText [r] ", CLOSER, BLOCK, "\n", 2, 10),
        Split::new(
            "refdef-and-code-span",
            "[r]: /u\n`<!-- stay:Split001\n-->` text [r] ",
            CLOSER,
            BLOCK,
            "\n",
            3,
            15,
        ),
        Split::new(
            "after-code-blocks",
            "```\n<!-- stay:Split001\n-->\n```\n\n    <!-- stay:Split001\n    -->\n\nText ",
            CLOSER,
            BLOCK,
            "\n",
            9,
            6,
        ),
        Split::new(
            "two",
            "Para.\n\n",
            CLOSER,
            BLOCK,
            "\n\nMore.\n<!-- stay:Split002\n-->\n",
            3,
            1,
        ),
    ];
    for case in cases {
        let Split {
            name,
            before,
            split,
            joined,
            after,
            line,
            column,
        } = case;
        let source = format!("{before}{split}{after}");
        assert!(
            markstay::find_markers(&source, 0)
                .iter()
                .all(|m| m.id.as_deref() != Some("Split001")),
            "{name}: markstay reads a marker"
        );
        let code = if joined.contains("subhash=") {
            "DROPPED_CHILD_ID"
        } else {
            "DROPPED_ID"
        };
        let findings = markstay::lint::lint_diff(&format!("{before}{joined}{after}"), &source);
        assert!(
            findings
                .iter()
                .any(|f| f.code == code && f.id.as_deref() == Some("Split001")),
            "{name}: {:?}",
            findings.iter().map(|f| (f.code, &f.id)).collect::<Vec<_>>()
        );

        let parsed = Document::parse(&source).map(|_| ()).expect_err(name);
        assert_eq!(parsed.message, "multi-line stay markers are unsupported");
        let error = refusal(name, &source);
        assert_eq!(error["code"], "unsupported_syntax", "{name}: {error}");
        assert_eq!(error["message"], parsed.message, "{name}: {error}");
        assert_eq!(error["line"], line, "{name}: {error}");
        assert_eq!(error["column"], column, "{name}: {error}");
        assert_eq!(
            error["supported_form"], "keep the whole stay marker on one line",
            "{name}: {error}"
        );
    }
}

/// The same shapes where the parser reads no HTML comment, and comments that
/// are no marker even on one line, leave the file readable.
#[test]
fn a_split_shape_that_is_no_live_marker_is_content() {
    for (name, source) in [
        ("fence", "```\n<!-- stay:Split001\n-->\n```\n"),
        ("indented-code", "    <!-- stay:Split001\n    -->\n"),
        ("code-span", "a `<!-- stay:Split001\n-->` b\n"),
        ("escaped", "a \\<!-- stay:Split001\n--> b\n"),
        ("blank-line", "a <!-- stay:Split001\n\n--> b\n"),
        ("prose-after-colon", "<!--\nstay: notes for later\n-->\n"),
        ("prose-after-id", "<!-- stay:Split001 and some words\n-->\n"),
        ("attribute", "x <b t=\"<!-- stay:Split001\n-->\">y</b>\n"),
        ("mdx", "{/* stay:Split001\n*/}\n"),
        ("frontmatter", "---\nk: v\n<!-- stay:Split001\n-->\n---\n"),
    ] {
        let source = format!("{source}\nKept. <!-- stay:Keep0001 -->\n");
        let doc = Document::parse(&source).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(doc.ids.contains_key("Keep0001"), "{name}");
        assert!(!doc.ids.contains_key("Split001"), "{name}");
    }
}

/// Where the pinned crate reads each marker of `source`, and whether §3.3 or
/// §3.5 makes it content there.
fn crate_reading(source: &str) -> Vec<(usize, bool, markstay::Marker)> {
    let starts: Vec<usize> = std::iter::once(0)
        .chain(source.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let code = markstay::code_lines(source);
    markstay::find_markers(source, 0)
        .into_iter()
        .map(|m| {
            let at = starts[m.line - 1] + m.column;
            (at, !markstay::marker_outside_code(&m, &code), m)
        })
        .collect()
}

const QUOTING: &str = "# T\n\n## Action\n<!-- stay:hAct0001 -->\n\n\
    - [ ] **One.** Quotes `<!-- stay:Quote001 subhash=sha256:1234 -->` twice, `<!-- stay:Quote001 -->`. <!-- stay:item0001 subhash=sha256:000000000000 -->\n\
    - [ ] **Two.** Quotes `<!-- stay:item0001 -->`, a live id. <!-- stay:item0002 subhash=sha256:000000000000 -->\n\n\
    Only `<!-- stay:Quote002 -->` here.\n";

/// markstay §3.5 (v1.12): a marker-shaped string inside a closed inline code
/// span names nothing, for Rivet and for the crate alike.
#[test]
fn a_marker_in_a_closed_code_span_is_content() {
    for source in [
        QUOTING.to_string(),
        QUOTING.replace('\n', "\r\n"),
        format!("---\nk: v\n---\n{QUOTING}"),
    ] {
        let doc = Document::parse(&source).unwrap();
        let live: Vec<usize> = doc.markers.iter().map(|m| m.lexical.span.start).collect();
        let theirs: Vec<usize> = crate_reading(&source)
            .iter()
            .filter(|(_, content, _)| !content)
            .map(|(at, ..)| *at)
            .collect();
        assert_eq!(live, theirs, "{source}");
        let ids: Vec<&str> = doc.ids.keys().map(String::as_str).collect();
        assert_eq!(ids, ["hAct0001", "item0001", "item0002"], "{source}");
        assert!(doc.conflicted.is_empty(), "{source}");
        // The quote stays in the digested body, as §8 has it.
        assert!(
            doc.item_body(0, 0).contains("`<!-- stay:Quote001 -->`"),
            "{source}"
        );
        assert!(
            markstay::lint::lint_document(&source)
                .1
                .iter()
                .all(|f| f.code != "DUPLICATE_ID"),
            "{source}"
        );
    }
    // An MDX form in a span does not make the file read-only either.
    let mdx = Document::parse("Quote `{/* stay:Quote001 */}` here.\n").unwrap();
    assert!(mdx.markers.is_empty() && mdx.write_blocker.is_none());
}

/// The bytes of a quoted marker are untouched by a guarded write beside it, and
/// a refused write leaves the whole file alone.
#[test]
fn a_guarded_write_leaves_a_quoted_marker_alone() {
    let dir = test_support::scratch("quoted-marker-write");
    std::fs::create_dir_all(dir.join(".rivet")).unwrap();
    let file = dir.join("a.md");
    std::fs::write(&file, QUOTING).unwrap();
    let project = Project::discover(&dir).unwrap();
    let run = |request: Value| {
        let request: Request = serde_json::from_value(request).unwrap();
        execute(Some(&project), request)
    };
    let guard =
        run(json!({"op": "get", "path": "a.md", "select": {"kind": "id", "id": "item0001"}}));
    assert_eq!(guard.exit, 0, "{}", guard.body);
    let write = |guard: &Value| {
        run(
            json!({"op": "write", "path": "a.md", "ops": [{"op": "set", "select": {"kind": "id", "id": "item0001"}, "guard": guard,
            "content": "[ ] **One.** Quotes `<!-- stay:Quote001 subhash=sha256:1234 -->` once."}]}),
        )
    };
    let stale = write(&json!("rivet:v1:item:00000000000000000000000000000000"));
    assert_ne!(stale.exit, 0, "{}", stale.body);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), QUOTING);

    let written = write(&guard.body["revision"]);
    assert_eq!(written.exit, 0, "{}", written.body);
    let after = std::fs::read_to_string(&file).unwrap();
    // Every byte outside the one rewritten item line, terminators included.
    let line = QUOTING.find("- [ ] **One.**").unwrap();
    let rest = line + QUOTING[line..].find('\n').unwrap();
    let one = after
        .strip_prefix(&QUOTING[..line])
        .and_then(|tail| tail.strip_suffix(&QUOTING[rest..]))
        .unwrap_or_else(|| panic!("bytes outside the item changed: {after:?}"));
    assert!(
        one.starts_with("- [ ] **One.** Quotes `<!-- stay:Quote001 subhash=sha256:1234 -->` once. <!-- stay:item0001 subhash=sha256:"),
        "{one}"
    );
    let doc = Document::parse(&after).unwrap();
    let (stored, computed) = (doc.lists[0].items[0].markers[0], doc.item_hash(0, 0));
    let stored = doc.markers[stored].lexical.subhash.clone().unwrap();
    assert_eq!(stored, computed[..stored.len()], "{after}");
    let findings = markstay::lint::lint_diff(QUOTING, &after);
    assert!(
        findings.iter().all(|f| f.level.as_str() != "error"),
        "{:?}",
        findings.iter().map(|f| (f.code, &f.id)).collect::<Vec<_>>()
    );
}

/// The two readings part only where markstay §5.4 lets them: Rivet asks the
/// parser, which finds spans the §3.5 scan stops short of or leaves live.
#[test]
fn a_code_span_the_line_scan_leaves_live_is_still_content_here() {
    for (name, source) in [
        (
            "raw-html-attribute",
            "a `<!-- stay:Quote001 -->`{=html} b\n",
        ),
        ("pipe", "a `x | <!-- stay:Quote001 -->` b\n"),
        ("after-a-tag", "a <b>x</b> `<!-- stay:Quote001 -->` b\n"),
        ("wrapped", "a `x\nb <!-- stay:Quote001 -->` c\n"),
    ] {
        assert!(!crate_reading(source)[0].1, "{name}");
        assert!(
            Document::parse(source).unwrap().markers.is_empty(),
            "{name}"
        );
    }
}

/// Whatever the scan makes content is content here too, over documents built
/// from the pieces that make inline code hard. The reverse error would report a
/// quoted example as a stay, and a write would then move or restamp it.
#[test]
fn no_marker_the_crate_reads_as_quoted_is_live() {
    #[rustfmt::skip]
    const PIECES: &[&str] = &[
        "`", "`", "`", "``", "```", "\\", "|", "{=html}", "<b>", "<a href=\"`\">",
        "<https://x/`>", "[a](b)", "[a](`)", "![i](", "[l]", "[l][", "]: /u", "[r]: /u\n",
        "[", "]", "{/* stay:mm */}", "{/*", "*/}", "<!-- stay:aa -->",
        "<!-- stay:cc subhash=sha256:abcd -->", "<!-- stay:dd x=\"`\" -->",
        "`<!-- stay:ee -->`", "``<!-- stay:gg -->``", "<!-- note -->", "<!--", "-->",
        "<div>\n", "</div>\n", "<script>", "</script>", "<pre>", "</pre>", "<?", "?>",
        "- ", "1. ", "> ", "- [ ] ", "  ", "    ", "\t", "\n", "\n", "\n\n", "\n\n",
        "```\n", "~~~\n", "# ", "===\n", "---\n", "text ", "\u{e9} ", "*", "\n- ",
        "\n> ", "| a | b |\n|---|---|\n",
    ];
    let mut rng = test_support::Rng(0x5ea1);
    let mut quoted = 0;
    for _ in 0..20_000 {
        let mut source = String::from(if rng.below(20) == 0 { "\u{feff}" } else { "" });
        for _ in 0..2 + rng.below(14) {
            source.push_str(PIECES[rng.below(PIECES.len())]);
        }
        let Ok(doc) = Document::parse(&source) else {
            continue;
        };
        let fences = markstay::fence_state(&source).inside;
        for (at, content, marker) in crate_reading(&source) {
            // §3.3's fences are not this rule: see the parser contract.
            if !content || fences.contains(&marker.line) {
                continue;
            }
            quoted += 1;
            assert!(
                doc.markers.iter().all(|m| m.lexical.span.start != at),
                "{source:?}: the marker at byte {at} is live"
            );
        }
    }
    assert!(quoted > 1000, "only {quoted} quoted markers were generated");
}
