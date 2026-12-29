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
    let start = first + skip;
    if skip > 0 && start <= last {
        let prefix = &doc.source[doc.lines[first]..doc.lines[start]];
        if !blank(prefix) && consumed(prefix) {
            return start;
        }
    }
    first
}

/// Only definitions disappear from the top-level CommonMark tree. Recover the
/// nonblank gaps with the same parser, then merge across nonblank marker-only
/// lines (§5.2). A duplicate label is still consumed and therefore still counts.
pub(super) fn include(doc: &Document, nodes: &mut Vec<Node>, live: &[Lexical]) {
    let mut runs: Vec<Node> = vec![];
    let mut line = 0;
    for end in nodes
        .iter()
        .map(|n| (n.first, n.last + 1))
        .chain([(doc.lines.len(), doc.lines.len())])
    {
        while line < end.0 {
            if blank(&doc.source[doc.lines[line]..doc.line_end(line)]) {
                line += 1;
                continue;
            }
            let first = line;
            while line < end.0 && !blank(&doc.source[doc.lines[line]..doc.line_end(line)]) {
                line += 1;
            }
            let span = Span {
                start: doc.lines[first],
                end: doc.line_end(line - 1),
            };
            if consumed(&doc.source[span.start..span.end]) {
                runs.push(Node {
                    first,
                    last: line - 1,
                    kind: "definition_run",
                    list: None,
                    heading: None,
                    marker_only: false,
                });
            }
        }
        line = end.1;
    }
    let mut merged: Vec<Node> = vec![];
    for run in runs {
        if let Some(previous) = merged.last_mut() {
            let gap = Span {
                start: doc.lines[previous.last + 1],
                end: doc.lines[run.first],
            };
            if (previous.last + 1..run.first)
                .all(|l| !blank(&doc.source[doc.lines[l]..doc.line_end(l)]))
                && only_markers(&doc.source, gap, live)
            {
                previous.last = run.last;
                continue;
            }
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
