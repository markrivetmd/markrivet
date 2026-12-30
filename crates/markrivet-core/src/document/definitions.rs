//! Source extents consumed as definitions by the pinned CommonMark parser.
use super::*;

fn blank(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_whitespace())
}

fn consumed(text: &str) -> bool {
    // Empty parser output alone is insufficient: comrak also consumes a BOM.
    // A source definition opens with a label, even when its label wraps.
    if !text.trim_start_matches([' ', '\t']).starts_with('[') {
        return false;
    }
    let arena = Arena::new();
    parse_document(
        &arena,
        text,
        &crate::markdown::options(crate::markdown::ParseMode::Document),
    )
    .first_child()
    .is_none()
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
    continuation: bool,
) -> usize {
    // Indented definitions keep their existing parser ownership. This rule
    // must also hold after a write changes a preceding list into a paragraph.
    if !label_start(
        &doc.source[doc.lines[first]..doc.line_end(first)],
        continuation,
    ) {
        return first;
    }
    let content_end = match node.data.borrow().value {
        NodeValue::Paragraph => last,
        NodeValue::Heading(h) if h.setext => last.saturating_sub(1),
        _ => return first,
    };
    let Some(inline_end) = node
        .children()
        .map(|n| last_line(n.data.borrow().sourcepos))
        .max()
    else {
        return first;
    };
    let skip = content_end.saturating_sub(inline_end);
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
    for start in (first + 1..=first + skip.min(last - first)).rev() {
        let prefix = &doc.source[doc.lines[first]..doc.lines[start]];
        if !blank(prefix) && consumed(prefix) {
            return start;
        }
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

fn label_start(text: &str, continuation: bool) -> bool {
    (continuation || !(text.starts_with(' ') || text.starts_with('\t')))
        && text.trim_start_matches([' ', '\t']).starts_with('[')
}

/// Consume only gaps omitted by the root parse, or prefixes it confirmed.
/// Indented definitions continue an established run but cannot start one.
fn gap(doc: &Document, mut line: usize, end: usize, runs: &mut Vec<Node>, active: &mut bool) {
    while line < end {
        if blank(&doc.source[doc.lines[line]..doc.line_end(line)]) {
            *active = false;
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
        let continuation = *active;
        if label_start(&doc.source[span.start..span.end], continuation) {
            runs.push(Node {
                first,
                parser_first: first,
                last: line - 1,
                kind: "definition_run",
                list: None,
                heading: None,
                marker_only: false,
            });
            *active = true;
        } else {
            *active = false;
        }
    }
}

/// The root parse confirms omitted definition gaps. Trim consumed prefixes and
/// classify gaps in source order, so the same continuation rule applies to both.
/// No list or item extent is changed, and no gap needs a second parse.
pub(super) fn include<'a>(
    doc: &Document,
    nodes: &mut Vec<Node>,
    live: &[Lexical],
    root: &'a AstNode<'a>,
) {
    let mut runs = vec![];
    // Only nonblank marker-only nodes can bridge an active run.
    let mut active = false;
    let mut line = 0;
    for (node, parsed) in nodes.iter_mut().zip(root.children()) {
        gap(doc, line, node.first, &mut runs, &mut active);
        let first = node.first;
        let continuation = active;
        node.first = content_start(doc, parsed, first, node.last, continuation);
        gap(doc, first, node.first, &mut runs, &mut active);
        if !node.marker_only
            || (node.first..=node.last)
                .any(|line| blank(&doc.source[doc.lines[line]..doc.line_end(line)]))
        {
            active = false;
        }
        line = node.last + 1;
    }
    gap(doc, line, doc.lines.len(), &mut runs, &mut active);
    let mut merged: Vec<Node> = vec![];
    for run in runs {
        if let Some(previous) = merged.last_mut()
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
