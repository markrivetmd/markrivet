//! `inspect`'s text runs: what each construct shows, how the two parses pair, and
//! whether a caller can find a run's place in the source by counting words.
use super::*;
use crate::test_support::Rng;

/// `(kind, text, struck, strong)` of every run, per block that has any list.
type Row<'a> = (&'a str, &'a str, bool, bool);

fn runs_of(source: &str) -> Vec<Vec<TextRun>> {
    let inspected = inspect(source);
    assert!(
        inspected.diagnostics.is_empty(),
        "{source:?}: {:?}",
        inspected.diagnostics
    );
    for block in &inspected.blocks {
        assert_eq!(
            block.text_runs.is_some(),
            matches!(block.kind.as_str(), "paragraph" | "heading" | "table_row"),
            "{source:?}: {block:?}"
        );
    }
    inspected
        .blocks
        .into_iter()
        .filter_map(|b| b.text_runs)
        .collect()
}

fn rows(runs: &[TextRun]) -> Vec<Row<'_>> {
    runs.iter()
        .map(|r| (r.kind.as_str(), r.text.as_str(), r.struck, r.strong))
        .collect()
}

/// The runs of a source with one paragraph or heading.
fn check(source: &str, expected: &[Row]) {
    let blocks = runs_of(source);
    assert_eq!(blocks.len(), 1, "{source:?}: {blocks:?}");
    assert_eq!(rows(&blocks[0]), expected, "{source:?}");
    assert!(blocks[0].iter().all(|r| r.cell.is_none()), "{source:?}");
}

#[test]
fn emphasis_that_closes_over_a_tilde_run_drops_it_as_an_opener() {
    check(
        "*~~a*~~b~~ **Disputed** (no date): 90 days~~",
        &[
            ("text", "~~a", false, false),
            ("text", "b", true, false),
            ("text", " ", false, false),
            ("text", "Disputed", false, true),
            ("text", " (no date): 90 days~~", false, false),
        ],
    );
}

#[test]
fn each_construct_shows_the_text_a_reader_sees() {
    for (source, expected) in [
        // Runs join only between text and line-break siblings.
        ("a b", &[("text", "a b", false, false)] as &[Row]),
        (
            "a **b** c",
            &[
                ("text", "a ", false, false),
                ("text", "b", false, true),
                ("text", " c", false, false),
            ],
        ),
        (
            "**a **b** c**",
            &[
                ("text", "a ", false, true),
                ("text", "b", false, true),
                ("text", " c", false, true),
            ],
        ),
        // Line breaks.
        ("a\n   b", &[("text", "a\nb", false, false)]),
        ("a  \nb", &[("text", "a\nb", false, false)]),
        ("a\\\nb", &[("text", "a\nb", false, false)]),
        ("> a\n> b", &[("text", "a\nb", false, false)]),
        // Escapes and references.
        ("\\*a\\* &amp; &#68;", &[("text", "*a* & D", false, false)]),
        // Code.
        ("`a`", &[("code", "a", false, false)]),
        ("`` a`b ``", &[("code", "a`b", false, false)]),
        ("`a\nb`", &[("code", "a b", false, false)]),
        ("`a\r\nb`", &[("code", "a b", false, false)]),
        ("` a`", &[("code", " a", false, false)]),
        // Raw HTML.
        (
            "a <del>b</del><!-- c\nd -->",
            &[
                ("text", "a ", false, false),
                ("html", "<del>", false, false),
                ("text", "b", false, false),
                ("html", "</del>", false, false),
                ("html", "<!-- c\nd -->", false, false),
            ],
        ),
        (
            "<b>a</b>",
            &[
                ("html", "<b>", false, false),
                ("text", "a", false, false),
                ("html", "</b>", false, false),
            ],
        ),
        // Emphasis, links and images give their text in place.
        (
            "a *b* [c **d**](/u 'title') ![e *f*](/g)",
            &[
                ("text", "a ", false, false),
                ("text", "b", false, false),
                ("text", " ", false, false),
                ("text", "c ", false, false),
                ("text", "d", false, true),
                ("text", " ", false, false),
                ("text", "e ", false, false),
                ("text", "f", false, false),
            ],
        ),
        (
            "[a][ref] <https://example.com/b>\n\n[ref]: /u 'title'",
            &[
                ("text", "a", false, false),
                ("text", " ", false, false),
                ("text", "https://example.com/b", false, false),
            ],
        ),
        // Delimiters that pair with nothing.
        ("~~a ** b` [c", &[("text", "~~a ** b` [c", false, false)]),
        // A checkbox belongs to the item.
        ("- [x] a", &[("text", "a", false, false)]),
        // A definition the block's span covers.
        ("[ref]: /u\na", &[("text", "a", false, false)]),
    ] {
        check(source, expected);
    }
}

#[test]
fn strikes_carry_through_nesting_and_containers() {
    for (source, expected) in [
        (
            "~~a **b `c` [d](/u)** e~~ f",
            &[
                ("text", "a ", true, false),
                ("text", "b ", true, true),
                ("code", "c", true, true),
                ("text", " ", true, true),
                ("text", "d", true, true),
                ("text", " e", true, false),
                ("text", " f", false, false),
            ] as &[Row],
        ),
        (
            "**a ~~b~~** <i>",
            &[
                ("text", "a ", false, true),
                ("text", "b", true, true),
                ("text", " ", false, false),
                ("html", "<i>", false, false),
            ],
        ),
        ("~~a\nb~~", &[("text", "a\nb", true, false)]),
        ("> ~~a\n> b~~", &[("text", "a\nb", true, false)]),
        ("# ~~a~~", &[("text", "a", true, false)]),
        ("~~a~~\n===", &[("text", "a", true, false)]),
        // One tilde strikes, as GFM has it.
        ("~a~", &[("text", "a", true, false)]),
        // None of these do.
        ("a ~~~b~~~", &[("text", "a ~~~b~~~", false, false)]),
        ("\\~\\~a\\~\\~", &[("text", "~~a~~", false, false)]),
        (
            "`~~`a`~~`",
            &[
                ("code", "~~", false, false),
                ("text", "a", false, false),
                ("code", "~~", false, false),
            ],
        ),
        (
            "<!-- ~~ -->a~~",
            &[
                ("html", "<!-- ~~ -->", false, false),
                ("text", "a~~", false, false),
            ],
        ),
    ] {
        // A line that opens with a comment is an HTML block, so lead with text.
        if source.starts_with("<!--") {
            let blocks = runs_of(&format!("b {source}"));
            assert_eq!(rows(&blocks[0])[1..], *expected, "{source:?}");
        } else {
            check(source, expected);
        }
    }
    let nested = runs_of("- a\n  - ~~b~~\n");
    assert_eq!(rows(&nested[0]), [("text", "a", false, false)]);
    assert_eq!(rows(&nested[1]), [("text", "b", true, false)]);
}

#[test]
fn a_shape_whose_inline_positions_are_wrong_still_reads_its_labels() {
    // Each source holds one open label and then one struck label.
    for source in [
        "[x](\n/u) **L** ~~**L**~~",
        "[x](/u 'a\nb') **L** ~~**L**~~",
        "> - a\n>\tb **L** ~~**L**~~",
        "a\n> b\nc **L** | ~~**L**~~\n--|--",
        "[b]: /v\n===\n**L** x ~~**L**~~\nh | i\n--|--",
        "p \\| **L**\n~~**L**~~ | i\n--|--",
    ] {
        let labels: Vec<bool> = runs_of(source)
            .into_iter()
            .flatten()
            .filter(|r| r.kind == "text" && r.strong && r.text == "L")
            .map(|r| r.struck)
            .collect();
        assert_eq!(labels, [false, true], "{source:?}");
    }
}

#[test]
fn table_rows_number_their_cells() {
    let blocks = runs_of(
        "| a | ~~b~~ | c |\n| --- | --- | --- |\n\
         | d | | **e** f |\n| g |\n| h | i | j | k |\n\
         | `l\\|m` | n\\|o | |\n| | | |\n",
    );
    let seen: Vec<Vec<_>> = blocks
        .iter()
        .map(|b| {
            b.iter()
                .map(|r| (r.cell.unwrap(), r.kind.as_str(), r.text.as_str()))
                .collect()
        })
        .collect();
    assert_eq!(
        seen,
        [
            vec![(0, "text", "a"), (1, "text", "b"), (2, "text", "c")],
            vec![(0, "text", "d"), (2, "text", "e"), (2, "text", " f")],
            vec![(0, "text", "g")],
            vec![(0, "text", "h"), (1, "text", "i"), (2, "text", "j")],
            vec![(0, "code", "l|m"), (1, "text", "n|o")],
            vec![],
        ]
    );
    assert!(blocks[0][1].struck && !blocks[0][0].struck);
    assert!(blocks[1][1].strong && !blocks[1][2].strong);
}

/// The block list of a parse without strikethrough, built here rather than by
/// `inspect`: kind, the line it starts on and the offset it ends at. A block whose
/// extent is not one is left out, as `inspect` drops it.
fn plain_blocks(source: &str) -> Vec<(String, usize, usize)> {
    let mut options = Options::default();
    options.extension.tasklist = true;
    options.extension.table = true;
    let starts = markers::line_starts(source);
    let arena = Arena::new();
    parse_document(&arena, source, &options)
        .descendants()
        .skip(1)
        .filter_map(|node| {
            let data = node.data.borrow();
            let (start, end) = (data.sourcepos.start, data.sourcepos.end);
            let (from, to) = (
                starts[start.line - 1] + start.column - 1,
                starts[end.line - 1] + end.column,
            );
            let reported = data.value.block() && !matches!(data.value, NodeValue::TableCell);
            (reported && source.get(from..to).is_some())
                .then(|| (data.value.xml_node_name().to_string(), start.line, to))
        })
        .collect()
}

fn listed(source: &str, inspected: &Inspection) -> Vec<(String, usize, usize)> {
    inspected
        .blocks
        .iter()
        .map(|b| (b.kind.clone(), line_at(source, b.span.start), b.span.end))
        .collect()
}

/// The 1-based line holding byte `at`.
fn line_at(source: &str, at: usize) -> usize {
    source.as_bytes()[..at]
        .iter()
        .filter(|b| **b == b'\n')
        .count()
        + 1
}

#[test]
fn task_boxes_read_in_one_parse_only_still_pair() {
    for (source, kinds, texts) in [
        ("- [ ]\n", vec!["list", "taskitem"], vec![]),
        (
            "- [ ]~~x~~\n",
            vec!["list", "item", "paragraph"],
            vec![vec![("text", "x", true, false)]],
        ),
        (
            "- [x] ~~x~~\n",
            vec!["list", "taskitem", "paragraph"],
            vec![vec![("text", "x", true, false)]],
        ),
    ] {
        let inspected = inspect(source);
        assert!(inspected.diagnostics.is_empty(), "{source:?}");
        assert_eq!(
            listed(source, &inspected),
            plain_blocks(source),
            "{source:?}"
        );
        let got: Vec<_> = inspected.blocks.iter().map(|b| b.kind.as_str()).collect();
        assert_eq!(got, kinds, "{source:?}");
        let blocks = runs_of(source);
        let got: Vec<_> = blocks.iter().map(|b| rows(b)).collect();
        assert_eq!(got, texts, "{source:?}");
    }
}

fn blank() -> Inspection {
    Inspection {
        revision: String::new(),
        blocks: vec![],
        sections: vec![],
        frontmatter: vec![],
        diagnostics: vec![],
    }
}

#[test]
fn parses_that_list_other_blocks_report_no_runs_and_say_so() {
    let source = "a\n\n# b\n";
    let arena = Arena::new();
    let parse = |text| parse_document(&arena, text, &options(ParseMode::TextRuns));
    let root = parse(source);
    for (other, pairs) in [
        ("c\n\n## d\n", true),
        ("a\n\n# b\n\nc\n", false), // one more
        ("a\n", false),             // one fewer
        ("# a\n\nb\n", false),      // the same count in other kinds
    ] {
        let shown = parse(other);
        assert_eq!(same_blocks(&block_nodes(root), &block_nodes(shown)), pairs);
        let mut result = blank();
        list_blocks(&mut result, source, 0, root, shown);
        let kinds: Vec<_> = result.blocks.iter().map(|b| b.kind.as_str()).collect();
        assert_eq!(kinds, ["paragraph", "heading"], "{other:?}");
        assert_eq!(result.sections.len(), 1, "{other:?}");
        assert!(
            result.blocks.iter().all(|b| b.text_runs.is_some() == pairs),
            "{other:?}"
        );
        let codes: Vec<_> = result.diagnostics.iter().map(|d| d.code).collect();
        let expected: &[_] = if pairs {
            &[]
        } else {
            &[crate::ErrorCode::UnsupportedSyntax]
        };
        assert_eq!(codes, expected, "{other:?}");
    }
}

#[test]
fn a_block_dropped_for_its_extent_leaves_the_next_its_own_runs() {
    let source = "a\n\nb\n\nc\n";
    let arena = Arena::new();
    let parse = || parse_document(&arena, source, &options(ParseMode::TextRuns));
    let (root, shown) = (parse(), parse());
    // No document is known to give such an extent, so break one by hand.
    let second = root.children().nth(1).unwrap();
    second.data.borrow_mut().sourcepos.end.column = 1000;
    let mut result = blank();
    list_blocks(&mut result, source, 0, root, shown);
    let texts: Vec<_> = result
        .blocks
        .iter()
        .map(|b| b.text_runs.as_ref().unwrap()[0].text.as_str())
        .collect();
    assert_eq!(texts, ["a", "c"]);
    assert_eq!(result.diagnostics.len(), 1);
    assert!(result.diagnostics[0].message.contains("invalid paragraph"));
}

#[test]
fn line_endings_a_bom_frontmatter_and_multibyte_text_change_no_run() {
    let body = "# é ~~日~~\n\na **b**\nc `d\ne`\n\n| ü | ~~ö~~ |\n| - | - |\n";
    let plain = runs_of(body);
    assert_eq!(
        rows(&plain[0]),
        [("text", "é ", false, false), ("text", "日", true, false)]
    );
    for source in [
        body.replace('\n', "\r\n"),
        format!("\u{feff}{body}"),
        format!("---\nk: ~~v~~\n---\n{body}"),
        format!("\u{feff}---\nk: v\n---\n{body}").replace('\n', "\r\n"),
    ] {
        assert_eq!(runs_of(&source), plain, "{source:?}");
    }
}

#[test]
fn deep_inline_nesting_does_not_exhaust_the_stack() {
    let depth = 20_000;
    let source = format!("{}x{}", "**a ".repeat(depth), " b**".repeat(depth));
    let runs = &runs_of(&source)[0];
    assert_eq!(runs.len(), 2 * depth - 1);
    assert!(runs.iter().all(|r| r.strong));
}

// The rest checks the rule docs/usage.md gives a caller for finding a run's
// place: pair the k-th copy of a word in the block's lines with the k-th in its
// runs, and leave the block alone when they cannot be trusted to line up.

const WORD: &str = "Disputed";
const LABEL: &str = "**Disputed**";

/// A block that shows text, with the whole source lines it covers.
struct Lines {
    kind: String,
    span: Span,
    runs: Vec<TextRun>,
    /// A table whose lines do not add up puts these lines in doubt.
    set_aside: bool,
}

fn blocks_with_lines(source: &str, inspected: &Inspection) -> Vec<Lines> {
    let starts = markers::line_starts(source);
    let last_line = |span: Span| line_at(source, span.end.max(span.start + 1) - 1);
    let mut out: Vec<Lines> = vec![];
    let blocks = &inspected.blocks;
    for (i, block) in blocks.iter().enumerate() {
        let Some(runs) = &block.text_runs else {
            continue;
        };
        let first = line_at(source, block.span.start);
        out.push(Lines {
            kind: match i.checked_sub(1).map(|p| blocks[p].kind.as_str()) {
                Some(parent @ ("item" | "taskitem")) => parent.into(),
                _ => block.kind.clone(),
            },
            span: Span {
                start: starts[first - 1],
                end: starts
                    .get(last_line(block.span))
                    .copied()
                    .unwrap_or(source.len()),
            },
            runs: runs.clone(),
            set_aside: false,
        });
        if i > 0 && blocks[i - 1].kind == "table" {
            let rows = blocks[i..]
                .iter()
                .take_while(|b| b.kind == "table_row")
                .count();
            if last_line(blocks[i - 1].span) != first + rows {
                for lines in out.iter_mut().rev().take(2) {
                    lines.set_aside = true;
                }
            }
        }
    }
    out
}

/// How often `WORD` occurs once numeric character references are read.
fn decoded_count(raw: &str) -> usize {
    let mut text = String::new();
    let mut rest = raw;
    while let Some(at) = rest.find("&#") {
        text.push_str(&rest[..at]);
        let tail = &rest[at + 2..];
        let (radix, digits) = match tail.strip_prefix(['x', 'X']) {
            Some(hex) => (16, hex),
            None => (10, tail),
        };
        let n = digits.chars().take_while(|c| c.is_digit(radix)).count();
        match u32::from_str_radix(&digits[..n], radix)
            .ok()
            .and_then(char::from_u32)
        {
            Some(c) => {
                text.push(c);
                rest = digits[n..].strip_prefix(';').unwrap_or(&digits[n..]);
            }
            None => {
                text.push_str("&#");
                rest = tail;
            }
        }
    }
    text.push_str(rest);
    text.matches(WORD).count()
}

/// Every label of one block as (source offset, struck), or `None` when the block
/// cannot be checked.
fn labels(source: &str, block: &Lines) -> Option<Vec<(usize, bool)>> {
    let raw = block.span.slice(source).unwrap();
    let bold = |r: &TextRun| r.kind == "text" && r.strong && r.text == WORD;
    if !raw.contains(LABEL) && !block.runs.iter().any(bold) {
        return Some(vec![]);
    }
    let places: Vec<usize> = raw
        .match_indices(WORD)
        .map(|(at, _)| block.span.start + at)
        .collect();
    let shown: Vec<&TextRun> = block
        .runs
        .iter()
        .flat_map(|r| r.text.matches(WORD).map(move |_| r))
        .collect();
    if block.set_aside || decoded_count(raw) != places.len() || places.len() != shown.len() {
        return None;
    }
    let mut found = vec![];
    for (at, run) in places.into_iter().zip(shown) {
        let before = source[..at].strip_suffix("**");
        let fenced = before.is_some() && source[at + WORD.len()..].starts_with("**");
        let escaped =
            before.is_some_and(|b| b.bytes().rev().take_while(|c| *c == b'\\').count() % 2 == 1);
        match (fenced, bold(run)) {
            (true, true) => found.push((at, run.struck)),
            (false, false) => {}
            (true, false) if run.kind != "text" || (escaped && !run.strong) => {}
            _ => return None,
        }
    }
    Some(found)
}

fn read(source: &str) -> Vec<Lines> {
    let inspected = inspect(source);
    // Parses that do not pair have a diagnostic too; only a bad extent may.
    assert!(
        inspected
            .diagnostics
            .iter()
            .all(|d| d.message.ends_with("parser extent")),
        "{source:?}: {:?}",
        inspected.diagnostics
    );
    assert_eq!(
        listed(source, &inspected),
        plain_blocks(source),
        "{source:?}"
    );
    blocks_with_lines(source, &inspected)
}

#[test]
fn a_caller_reads_a_label_at_its_place_or_leaves_its_block_unchecked() {
    let at = |source: &str, n: usize| source.match_indices(WORD).nth(n).unwrap().0;
    for (source, expected) in [
        // A reference that spells the word cancels one in a destination.
        (
            "[x](**Disputed**) **Disputed** (no date): 90 days ~~**&#68;isputed**~~",
            vec![None],
        ),
        // A body row is listed from its header's column.
        (
            "   | h |\n   | --- |\n**Disputed** (no date): 90 days [x](**Disputed**)",
            vec![Some(vec![]), None],
        ),
        (
            "   | h |\n   | --- |\n**Disputed** (no date): 90 days",
            vec![Some(vec![]), Some(vec![(0, false)])],
        ),
        // Drained definitions put the rows and the paragraph some lines early.
        (
            "- [b]: /v '**Disputed**'\n  ===\n  ~~**Disputed**~~ x\n  h | i\n  -|-",
            vec![None, None],
        ),
        // A label used as a reference label, shown or not.
        ("[x][Disputed] **Disputed**\n\n[Disputed]: /u", vec![None]),
        (
            "[Disputed] ~~**Disputed**~~\n\n[Disputed]: /u",
            vec![Some(vec![(1, true)])],
        ),
        ("**Disputed**", vec![Some(vec![(0, false)])]),
        (
            "a `**Disputed**` ~~**Disputed**~~",
            vec![Some(vec![(1, true)])],
        ),
        ("\\**Disputed** **Disputed**", vec![Some(vec![(1, false)])]),
        ("__Disputed__", vec![None]),
        ("**x**Disputed**y**", vec![None]),
        ("Disputed, plainly", vec![Some(vec![])]),
    ] {
        let expected: Vec<Option<Vec<(usize, bool)>>> = expected
            .into_iter()
            .map(|b: Option<Vec<(usize, bool)>>| {
                b.map(|l| l.into_iter().map(|(n, s)| (at(source, n), s)).collect())
            })
            .collect();
        let got: Vec<_> = read(source)
            .iter()
            .map(|b| if b.set_aside { None } else { labels(source, b) })
            .collect();
        assert_eq!(got, expected, "{source:?}");
    }
}

/// `source` with its k-th `WORD` replaced by a word of the same length that
/// occurs nowhere else, so a run of the twin names its own place.
fn twin(source: &str) -> (String, Vec<(usize, String)>) {
    let mut out = source.to_string();
    let words: Vec<(usize, String)> = source
        .match_indices(WORD)
        .enumerate()
        .map(|(k, (at, _))| (at, format!("Dis{k:05}")))
        .collect();
    for (at, word) in &words {
        out.replace_range(*at..at + WORD.len(), word);
    }
    (out, words)
}

fn pick<'a>(rng: &mut Rng, from: &[&'a str]) -> &'a str {
    from[rng.below(from.len())]
}

/// Fragments strung together: inline shapes, containers, definitions, underlines.
fn mixed(rng: &mut Rng) -> String {
    const INLINE: &[&str] = &[
        "**Disputed**",
        "**Disputed**",
        "**Disputed**",
        "~~",
        "~~",
        "~",
        "*",
        "**",
        "***",
        "~~~",
        "`",
        "``",
        "Disputed",
        "__Disputed__",
        "<!-- ",
        " -->",
        "<b>",
        "</b>",
        "[",
        "](/u)",
        "](/Disputed)",
        "](/u 'Disputed')",
        "](\n/u)",
        "](/u\n'~~t')",
        "](**Disputed**)",
        "[x](**Disputed**)",
        "![",
        "\\",
        "\\|",
        "|",
        " | ",
        "a",
        "b ",
        " ",
        "\n",
        "\n",
        "  \n",
        "\\\n",
        "[a]",
        "[x][a]",
        "&amp;",
        "&copy;",
        "&#68;isputed",
        "**&#68;isputed**",
        "(x, 2026-01-01)",
        ": ",
        "<https://example.com/Disputed>",
        "[ ]",
    ];
    const LEAD: &[&str] = &[
        "", "", "", "> ", ">", "- ", "- [ ] ", "- [x] ", "1. ", "  ", "    ", "\t", "# ", "## ",
        "  > ", "- > ", " ", "\\",
    ];
    const LINE: &[&str] = &[
        "-|-",
        "> -|-",
        "|-|-|",
        "===",
        "---",
        "[a]: /u",
        "[b]: /v '`c`'",
        "[c]: /d 'Disputed'",
        "",
        "",
        "```",
        "<div>",
        "- [ ]",
        "- [ ]~~x~~",
        "a | b | **Disputed** | ~~**Disputed**~~",
    ];
    let mut out = String::new();
    for _ in 0..1 + rng.below(7) {
        if rng.below(3) == 0 {
            out.push_str(pick(rng, LINE));
        } else {
            for _ in 0..rng.below(3) {
                out.push_str(pick(rng, LEAD));
            }
            for _ in 0..1 + rng.below(9) {
                out.push_str(pick(rng, INLINE));
            }
        }
        out.push('\n');
    }
    out
}

/// One table, below optional definitions, a failed underline and paragraph
/// lines, in a container, each row indented on its own and short or long.
fn table(rng: &mut Rng) -> String {
    const CELL: &[&str] = &[
        "**Disputed**",
        "~~**Disputed**~~",
        "Disputed",
        "`**Disputed**`",
        "a",
        "",
        "[x](**Disputed**)",
        "a \\| b",
        "~~x **Disputed**~~",
        "<!-- **Disputed** -->",
        "**Disputed** (x, 2026-01-01)",
        "\\**Disputed**",
        "[x](/u)",
        "**&#68;isputed**",
        "&#x44;isputed",
    ];
    const INDENT: &[&str] = &["", "", "", " ", "  ", "   ", "    ", "\t"];
    const ABOVE: &[&str] = &[
        "p **Disputed**",
        "~~**Disputed**~~ q",
        "# h **Disputed**",
        "",
        "",
        "t",
        "```\nDisputed\n```",
        "<!-- Disputed -->",
    ];
    const DEFINITION: &[&str] = &[
        "[a]: /u",
        "[b]: /v '**Disputed**'",
        "[c]:\n/w",
        "[d]: /x 'a\nDisputed'",
        "[e]: </**Disputed**>",
    ];
    const UNDERLINE: &[&str] = &["===", "---", "=", "-", " ---", "--- ", "***"];
    const TAIL: &[&str] = &["x", "", "[y](\n/u)", "`a\nb`", "| z", "\\"];
    const BELOW: &[&str] = &[
        "",
        "# h **Disputed**",
        "---",
        "> q **Disputed**",
        "- **Disputed**",
        "===",
        "\n**Disputed**",
    ];
    const CONTAINER: &[(&str, &str)] = &[
        ("", ""),
        ("", ""),
        ("", ""),
        ("> ", "> "),
        ("- ", "  "),
        ("> > ", "> > "),
        ("1. ", "   "),
        ("- > ", "  > "),
        ("- [ ] ", "      "),
    ];
    let row = |rng: &mut Rng, cells: usize| {
        let cells: Vec<&str> = (0..cells).map(|_| pick(rng, CELL)).collect();
        let cells = cells.join(" | ");
        let indent = pick(rng, INDENT);
        match rng.below(3) {
            0 => format!("{indent}| {cells} |"),
            1 => format!("{indent}{cells}"),
            _ => format!("{indent}{cells} |"),
        }
    };
    let mut lines: Vec<String> = vec![];
    for _ in 0..rng.below(3) {
        lines.push(pick(rng, ABOVE).into());
    }
    for _ in 0..rng.below(4) {
        lines.push(pick(rng, DEFINITION).into());
    }
    if rng.below(2) == 0 {
        lines.push(pick(rng, UNDERLINE).into());
    }
    for _ in 0..rng.below(3) {
        let (indent, cell, tail) = (pick(rng, INDENT), pick(rng, CELL), pick(rng, TAIL));
        lines.push(format!("{indent}{cell} {tail}"));
    }
    let columns = 1 + rng.below(3);
    lines.push(row(rng, columns));
    let dashes = vec![pick(rng, &["-", "--", ":-", "-:", "---"]); columns].join("|");
    let (indent, open, close) = (
        pick(rng, INDENT),
        pick(rng, &["|", "|", ""]),
        pick(rng, &["|", "|", ""]),
    );
    lines.push(format!("{indent}{open}{dashes}{close}"));
    for _ in 0..rng.below(4) {
        let cells = (columns + rng.below(3)).saturating_sub(1).max(1);
        lines.push(row(rng, cells));
    }
    if rng.below(2) == 0 {
        lines.push(pick(rng, BELOW).into());
    }
    let (first, next) = CONTAINER[rng.below(CONTAINER.len())];
    let mut out = String::new();
    for (n, line) in lines.join("\n").split('\n').enumerate() {
        if n == 0 {
            out.push_str(first);
        } else if rng.below(12) != 0 {
            out.push_str(next);
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

#[test]
fn counted_words_place_every_label_of_generated_documents() {
    // Labels read, by the kind of block, unstruck and struck.
    let mut seen: std::collections::BTreeMap<String, [usize; 2]> = Default::default();
    let mut aside = 0;
    for seed in 0..20_000u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut source = if seed % 2 == 0 {
            mixed(&mut rng)
        } else {
            table(&mut rng)
        };
        // Frontmatter would hide what the document is here to show.
        if source.starts_with("---") {
            source.insert(0, '\n');
        }
        let blocks = read(&source);
        let (twin, words) = twin(&source);
        let twins = read(&twin);
        assert_eq!(blocks.len(), twins.len(), "{source:?}");
        for (block, twin) in blocks.iter().zip(&twins) {
            let place = |text: &str| words.iter().find(|(_, w)| w == text).map(|(at, _)| *at);
            let truth: Vec<(usize, bool)> = twin
                .runs
                .iter()
                .filter(|r| r.kind == "text" && r.strong)
                .filter_map(|r| Some((place(&r.text)?, r.struck)))
                .filter(|(at, _)| {
                    source[..*at].ends_with("**") && source[at + WORD.len()..].starts_with("**")
                })
                .collect();
            if block.set_aside {
                aside += 1;
            } else {
                // What the rule rests on: shown words are in the block's own
                // lines, in order.
                let mut from = block.span.start;
                for (at, word) in &words {
                    if twin.runs.iter().any(|r| r.text.contains(word)) {
                        assert!(
                            from <= *at && *at < block.span.end,
                            "{source:?}: {word} at {at} is outside its {}",
                            block.kind
                        );
                        from = *at;
                    }
                }
                let order: Vec<usize> = twin
                    .runs
                    .iter()
                    .flat_map(|r| {
                        words
                            .iter()
                            .filter(|(_, w)| r.text.contains(w))
                            .map(|(at, _)| *at)
                    })
                    .collect();
                assert!(order.is_sorted(), "{source:?}: {order:?}");
            }
            let Some(read) = labels(&source, block) else {
                continue;
            };
            assert_eq!(read, truth, "{source:?}: {}", block.kind);
            let count = seen.entry(block.kind.clone()).or_default();
            for (_, struck) in read {
                count[usize::from(struck)] += 1;
            }
        }
    }
    eprintln!("labels read [open, struck]: {seen:?}; blocks set aside: {aside}");
    // Well under what these seeds give, so "unchecked" cannot become the answer.
    for kind in ["paragraph", "heading", "item", "taskitem", "table_row"] {
        let [open, struck] = seen.get(kind).copied().unwrap_or_default();
        assert!(open >= 1000 && struck >= 200, "{kind}: {open}, {struck}");
    }
    assert!(aside > 0, "no table was set aside");
}
