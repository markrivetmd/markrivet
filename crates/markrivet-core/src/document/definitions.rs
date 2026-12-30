//! Source extents consumed as definitions by the pinned CommonMark parser.
use super::*;

#[cfg(test)]
thread_local! {
    static PROBES: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

fn blank(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_whitespace())
}

// A necessary condition, not a definition parser: the first unescaped closing
// bracket must be followed by a colon. Avoid prefix parses for wrapped inline
// links whose consumed newlines also create an inline-position deficit.
fn possible_definition(text: &str) -> bool {
    let bytes = text.trim_start_matches([' ', '\t']).as_bytes();
    let mut at = 1;
    while at < bytes.len() {
        match bytes[at] {
            b']' => return bytes.get(at + 1) == Some(&b':'),
            b'[' => return false,
            b'\\' if bytes.get(at + 1).is_some_and(u8::is_ascii_punctuation) => at += 1,
            _ => {}
        }
        at += 1;
    }
    false
}

// Return the next upper bound on the consumed prefix, or None when the whole
// prefix was consumed. A failed prefix parse supplies its own inline deficit;
// do not retry every successively shorter prefix.
fn prefix_bound(text: &str) -> Option<usize> {
    #[cfg(test)]
    PROBES.with(|p| p.set((p.get().0 + 1, p.get().1 + text.len())));
    let arena = Arena::new();
    let root = parse_document(
        &arena,
        text,
        &crate::markdown::options(crate::markdown::ParseMode::Document),
    );
    root.first_child().map(|node| {
        let first = node.data.borrow().sourcepos.start.line - 1;
        first + inline_deficit(node, last_line(node.data.borrow().sourcepos))
    })
}

fn inline_deficit<'a>(node: &'a AstNode<'a>, last: usize) -> usize {
    let content_end = match node.data.borrow().value {
        NodeValue::Paragraph => last,
        NodeValue::Heading(h) if h.setext => last.saturating_sub(1),
        _ => return 0,
    };
    node.children()
        .map(|n| last_line(n.data.borrow().sourcepos))
        .max()
        .map_or(0, |end| content_end.saturating_sub(end))
}

/// Cache the list guard that the original parser tree grants. Synthesized
/// runs change attachment, but cannot shrink an existing list authority.
pub(super) fn preserve_list_guards(doc: &mut Document, nodes: &[Node], live: &[Lexical]) {
    let mut previous: Option<usize> = None;
    for node in nodes {
        let list = if node.marker_only {
            if let Some(l) = previous {
                doc.lists[l].guard_end = doc.line_end(node.last);
            }
            previous
        } else {
            previous = node.list;
            node.list
        };
        let Some(list) = list else { continue };
        let start = doc.lines[node.parser_first];
        let end = doc.line_end(node.last);
        let first = live.partition_point(|m| m.span.start < start);
        for (index, marker) in live
            .iter()
            .enumerate()
            .skip(first)
            .take_while(|(_, m)| m.span.start < end)
        {
            if !marker.malformed && !marker.has_subhash {
                doc.lists[list].guard_markers.push(index);
            }
        }
    }
}

/// Comrak keeps a paragraph's original start after consuming its definitions,
/// including when it becomes a setext heading. Its inline positions still count
/// from that start. The difference at the content end locates the consumed
/// prefix; confirm it with the parser, rather than matching rendered text or
/// reimplementing the reference-definition grammar.
pub(super) fn content_start<'a>(
    doc: &Document,
    node: &'a AstNode<'a>,
    first: usize,
    last: usize,
) -> usize {
    // Indented definitions keep their existing parser ownership. This rule
    // must also hold after a write changes a preceding list into a paragraph.
    if !doc.source[doc.lines[first]..].starts_with('[') {
        return first;
    }
    if !possible_definition(&doc.source[doc.lines[first]..doc.line_end(last)]) {
        return first;
    }
    let skip = inline_deficit(node, last);
    // A single one-line text node cannot have swallowed source newlines as a
    // link, code span or HTML token can. Its missing prefix was consumed by
    // the root parse itself; do not parse that same prefix again.
    if skip > 0 && first + skip <= last && node.first_child().is_some_and(|child| {
        child.next_sibling().is_none()
            && matches!(&child.data.borrow().value, NodeValue::Text(text) if !text.contains('\n'))
    }) {
        return first + skip;
    }
    // Inline link parsing can consume additional newlines without advancing
    // inline source positions. The deficit is an upper bound, not an exact
    // prefix length; only the parser decides which prefix is definitions.
    let mut limit = skip.min(last - first);
    // A label that cannot open a definition cannot extend an already complete
    // definition prefix. Confirm the shorter prefix once, before probing large
    // slices of wrapped links. An unfinished multiline title fails that check
    // and keeps the parser-feedback path below.
    for start in first + 1..=first + limit {
        let rest = &doc.source[doc.lines[start]..doc.line_end(last)];
        if rest.trim_start_matches([' ', '\t']).starts_with('[') && !possible_definition(rest) {
            if prefix_bound(&doc.source[doc.lines[first]..doc.lines[start]]).is_none() {
                return start;
            }
            break;
        }
    }
    while limit > 0 {
        let start = first + limit;
        let prefix = &doc.source[doc.lines[first]..doc.lines[start]];
        let Some(next) = prefix_bound(prefix) else {
            return start;
        };
        // There is content in this prefix, so a valid bound is strictly lower.
        limit = next.min(limit - 1);
    }
    first
}

fn joins(doc: &Document, last: usize, first: usize, live: &[Lexical]) -> bool {
    let gap = Span {
        start: doc.lines[last + 1],
        end: doc.lines[first],
    };
    (last + 1..first).all(|l| !blank(&doc.source[doc.lines[l]..doc.line_end(l)]))
        && only_markers(&doc.source, gap, live)
}

/// Consume only gaps omitted by the root parse, or prefixes it confirmed.
/// Only a gap starting at column zero becomes a run. Indented lines directly
/// under that definition stay in its gap; a marker-only block starts another gap.
fn gap(doc: &Document, mut line: usize, end: usize, runs: &mut Vec<Node>) {
    while line < end {
        if blank(&doc.source[doc.lines[line]..doc.line_end(line)]) {
            line += 1;
            continue;
        }
        let first = line;
        while line < end && !blank(&doc.source[doc.lines[line]..doc.line_end(line)]) {
            line += 1;
        }
        let span = Span {
            start: doc.lines[first],
            end: doc.line_end(line - 1),
        };
        if doc.source[span.start..span.end].starts_with('[') {
            runs.push(Node {
                first,
                parser_first: first,
                last: line - 1,
                kind: "definition_run",
                list: None,
                heading: None,
                marker_only: false,
            });
        }
    }
}

/// The root parse confirms omitted definition gaps. Trim consumed prefixes and
/// classify gaps in source order, using the same column-zero rule for both.
/// No list or item extent is changed, and no gap needs a second parse.
pub(super) fn include<'a>(
    doc: &Document,
    nodes: &mut Vec<Node>,
    live: &[Lexical],
    root: &'a AstNode<'a>,
) {
    let mut runs = vec![];
    // Keep the original section scope even when a setext heading consumes a
    // definition prefix. A preceding run cannot own bytes in that section.
    let section_starts: BTreeSet<usize> = nodes
        .iter()
        .filter(|node| node.heading.is_some())
        .map(|node| node.parser_first)
        .collect();
    let mut line = 0;
    for (node, parsed) in nodes.iter_mut().zip(root.children()) {
        gap(doc, line, node.first, &mut runs);
        let first = node.first;
        node.first = content_start(doc, parsed, first, node.last);
        gap(doc, first, node.first, &mut runs);
        line = node.last + 1;
    }
    gap(doc, line, doc.lines.len(), &mut runs);
    let mut merged: Vec<Node> = vec![];
    for run in runs {
        if let Some(previous) = merged.last_mut()
            && !section_starts.contains(&run.first)
            && joins(doc, previous.last, run.first, live)
        {
            previous.last = run.last;
            continue;
        }
        merged.push(run);
    }
    nodes.retain(|node| {
        let after = merged.partition_point(|run| run.first <= node.first);
        after == 0 || node.last > merged[after - 1].last
    });
    nodes.extend(merged);
    nodes.sort_by_key(|n| n.first);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapped_links_use_bounded_prefix_probes() {
        for nl in ["\n", "\r\n"] {
            for prefix in ["", "[r]: /u\n", "[r]: /u\n[s]: /v\n"] {
                let text = format!("{prefix}{}", "[x](\n/u)\n".repeat(4096)).replace('\n', nl);
                PROBES.with(|p| p.set((0, 0)));
                let doc = Document::parse(&text).unwrap();
                let (count, bytes) = PROBES.with(|p| p.get());
                assert!(
                    count <= 16 && bytes <= 4 * text.len(),
                    "{count} probes, {bytes} bytes"
                );
                if prefix.is_empty() {
                    assert_eq!(count, 0);
                    assert_eq!(doc.blocks.len(), 1);
                } else {
                    assert_eq!(doc.blocks[0].kind, "definition_run");
                    assert_eq!(doc.blocks[1].span.start, prefix.replace('\n', nl).len());
                    assert_eq!(count, 1);
                    assert_eq!(bytes, prefix.replace('\n', nl).len());
                }
            }
        }
    }

    #[test]
    fn wrapped_link_lines_inside_definition_titles_do_not_end_the_prefix() {
        for nl in ["\n", "\r\n"] {
            let prefix = "[r]: /u\n\"Title\n[x](\n/u)\nEnd\"\n".replace('\n', nl);
            let text = format!("{prefix}{}", "See [x](\n/u).\n".replace('\n', nl));
            let doc = Document::parse(&text).unwrap();
            assert_eq!(doc.blocks.len(), 2);
            assert_eq!(doc.blocks[0].kind, "definition_run");
            assert_eq!(
                doc.blocks[0].span.slice(&text),
                Some(prefix.trim_end_matches(['\r', '\n']))
            );
            assert_eq!(doc.blocks[1].span.start, prefix.len());
        }
    }

    #[test]
    fn wrapped_prose_bounds_the_parser_feedback_path() {
        for nl in ["\n", "\r\n"] {
            let prefix = "[r]: /u\n".replace('\n', nl);
            let text = format!(
                "{prefix}{}",
                "See [x](\n/u).\n".repeat(4096).replace('\n', nl)
            );
            PROBES.with(|p| p.set((0, 0)));
            let doc = Document::parse(&text).unwrap();
            let (count, bytes) = PROBES.with(|p| p.get());
            assert!(
                count > 1 && count <= 16 && bytes <= 4 * text.len(),
                "{count} probes, {bytes} bytes"
            );
            assert_eq!(doc.blocks.len(), 2);
            assert_eq!(doc.blocks[0].kind, "definition_run");
            assert_eq!(doc.blocks[1].span.start, prefix.len());
        }
    }
}
