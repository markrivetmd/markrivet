use crate::document::Document;
use crate::markers;
use crate::{Diagnostic, Span, contract::unsupported, revision};
use comrak::{
    Arena, Options,
    arena_tree::NodeEdge,
    nodes::{AstNode, NodeValue},
    parse_document,
};
use serde::{Deserialize, Serialize};

/// Inspection exposes GFM tables; the editing contract treats them as paragraphs.
#[derive(Clone, Copy)]
pub(crate) enum ParseMode {
    Document,
    Inspection,
    /// `Inspection` plus strikethrough, for [`text_runs`] only.
    TextRuns,
    LinkReport,
    /// GitHub Flavored Markdown as its specification has it, for [`raw_html`] and
    /// [`page_less`] only.
    Gfm,
    /// `Gfm` with what GitHub adds when it shows a file: footnotes, alerts, maths and
    /// heading anchors. The two read some files differently.
    GitHub,
}

/// Keep every parse used for planning, extraction and verification on the same
/// dialect. `LinkReport` alone turns `autolink` on, so bare URLs count as links;
/// only [`link_targets`] reads it, and no guard, plan or verification does. The
/// same holds for `TextRuns`. `Gfm` and `GitHub` decide nothing that is written
/// either: they are a second look at the page a stay is dropped from.
pub(crate) fn options(mode: ParseMode) -> Options<'static> {
    let mut options = Options::default();
    options.extension.tasklist = true;
    let github = matches!(mode, ParseMode::GitHub);
    let gfm = github || matches!(mode, ParseMode::Gfm);
    options.extension.table = gfm || matches!(mode, ParseMode::Inspection | ParseMode::TextRuns);
    options.extension.strikethrough = gfm || matches!(mode, ParseMode::TextRuns);
    options.extension.autolink = gfm || matches!(mode, ParseMode::LinkReport);
    options.extension.footnotes = github;
    options.extension.alerts = github;
    options.extension.math_dollars = github;
    options.extension.math_code = github;
    options.extension.header_id_prefix = github.then(String::new);
    options
}

/// Link and image destinations of `body` (no BOM or frontmatter) as the parser
/// reports them, in document order, repeats kept.
pub(crate) fn link_targets(body: &str) -> Vec<String> {
    let arena = Arena::new();
    let root = parse_document(&arena, body, &options(ParseMode::LinkReport));
    root.descendants()
        .filter_map(|n| match &n.data.borrow().value {
            NodeValue::Link(link) | NodeValue::Image(link) => Some(link.url.clone()),
            _ => None,
        })
        .collect()
}

/// Ask the pinned parser whether any candidate definition label resolves. This
/// also finds unused definitions, which have no paragraph extent in the AST.
pub(crate) fn has_reference_definition(source: &str) -> Result<bool, Diagnostic> {
    let bytes = source.as_bytes();
    let mut labels = std::collections::BTreeSet::new();
    let mut open = None;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        match bytes[i] {
            b'[' => open = Some(i + 1),
            b']' => {
                if let Some(start) = open
                    && bytes.get(i + 1) == Some(&b':')
                    && i - start <= 1000
                    && !source[start..i].trim().is_empty()
                {
                    labels.insert(source[start..i].to_string());
                    if labels.len() > 4096 {
                        return Err(Diagnostic::new(
                            crate::ErrorCode::LimitExceeded,
                            "reference definition scan exceeds 4096 candidate labels",
                        ));
                    }
                }
                open = None;
            }
            _ => {}
        }
        if open.is_some_and(|start| i.saturating_sub(start) > 1000) {
            open = None;
        }
        i += 1;
    }
    if labels.is_empty() {
        return Ok(false);
    }
    let mut text = format!("{source}\n\n");
    let mut line = source.bytes().filter(|b| *b == b'\n').count() + 3;
    let mut probes = std::collections::BTreeMap::new();
    for (index, label) in labels.into_iter().enumerate() {
        let name = format!("rivetMoveProbe{index}");
        probes.insert(line, name.clone());
        text.push_str(&format!("[{name}][{label}]\n\n"));
        line += label.bytes().filter(|b| *b == b'\n').count() + 2;
        if text.len() > 16 * 1024 * 1024 {
            return Err(Diagnostic::new(
                crate::ErrorCode::LimitExceeded,
                "reference definition scan exceeds 16 MiB",
            ));
        }
    }
    let arena = Arena::new();
    let root = parse_document(&arena, &text, &options(ParseMode::Document));
    for paragraph in root.children() {
        let data = paragraph.data.borrow();
        if !matches!(data.value, NodeValue::Paragraph) {
            continue;
        }
        let Some(name) = probes.get(&data.sourcepos.start.line) else {
            continue;
        };
        let children: Vec<_> = paragraph.children().collect();
        if let [link] = children.as_slice()
            && matches!(link.data.borrow().value, NodeValue::Link(_))
        {
            let content: Vec<_> = link.children().collect();
            if let [text] = content.as_slice()
                && matches!(&text.data.borrow().value,NodeValue::Text(t) if t.as_ref()==name)
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceBlock {
    pub kind: &'static str,
    pub span: Span,
    pub parent: Option<usize>,
}

/// The write dialect's block tree, including paragraphs inside lists and quotes.
/// Inline nodes are omitted so changing inline Markdown remains a source edit.
pub(crate) fn block_layout(doc: &Document) -> Vec<SourceBlock> {
    let arena = Arena::new();
    let root = parse_document(
        &arena,
        &doc.source[doc.body_start..],
        &options(ParseMode::Document),
    );
    let mut nodes = std::collections::HashMap::new();
    let mut blocks = vec![];
    for node in root.descendants().skip(1) {
        let data = node.data.borrow();
        if !data.value.block() {
            continue;
        }
        let p = data.sourcepos;
        let start = doc.lines[p.start.line - 1] + p.start.column - 1;
        let end = doc.lines[p.end.line - 1] + p.end.column;
        let parent = node
            .parent()
            .and_then(|parent| nodes.get(&std::ptr::from_ref(parent)).copied());
        nodes.insert(std::ptr::from_ref(node), blocks.len());
        blocks.push(SourceBlock {
            kind: data.value.xml_node_name(),
            span: Span { start, end },
            parent,
        });
    }
    blocks
}

/// Whole source lines of top-level parser paragraphs and headings, before
/// definition prefixes are split into identity blocks. Write permissions that
/// predate definition-run identity continue to use these parser boundaries.
pub(crate) fn source_text_blocks(doc: &Document) -> Vec<SourceBlock> {
    block_layout(doc)
        .into_iter()
        .filter(|p| p.parent.is_none() && matches!(p.kind, "paragraph" | "heading"))
        .map(|mut p| {
            p.span = Span {
                start: doc.lines[doc.line_of(p.span.start)],
                end: doc.line_end(doc.line_of(p.span.end.saturating_sub(1))),
            };
            p
        })
        .collect()
}

pub(crate) fn parser_block_span(doc: &Document, block: usize) -> Span {
    let block = &doc.blocks[block];
    if !matches!(block.kind, "paragraph" | "heading")
        || !doc.blocks.iter().any(|b| b.kind == "definition_run")
    {
        return block.span;
    }
    source_text_blocks(doc)
        .into_iter()
        .find(|p| {
            p.kind == block.kind && p.span.end == block.span.end && p.span.start <= block.span.start
        })
        .map_or(block.span, |p| p.span)
}

/// Whether an unticked task starts inside `within`, at any depth: the item model
/// omits nested and quoted ones. The whole body is parsed, since a reference
/// definition outside `within` can decide whether `[ ]` reads as a checkbox.
pub(crate) fn has_open_task(doc: &Document, within: Span) -> bool {
    let arena = Arena::new();
    let root = parse_document(
        &arena,
        &doc.source[doc.body_start..],
        &options(ParseMode::Document),
    );
    root.descendants().any(|node| {
        let data = node.data.borrow();
        matches!(&data.value, NodeValue::TaskItem(task) if task.symbol.is_none())
            && within.contains(doc.lines[data.sourcepos.start.line - 1])
    })
}

#[derive(Default)]
struct PrefixCursor {
    byte: usize,
    column: usize,
    partial_tab: bool,
}

impl PrefixCursor {
    fn advance(&mut self, line: &[u8], mut columns: usize) {
        while columns > 0 && self.byte < line.len() {
            let width = if line[self.byte] == b'\t' {
                4 - self.column % 4
            } else {
                1
            };
            let taken = columns.min(width);
            self.column += taken;
            columns -= taken;
            self.partial_tab = taken < width;
            if self.partial_tab {
                break;
            }
            self.byte += 1;
        }
    }

    fn nonspace(&self, line: &[u8]) -> (usize, usize) {
        let (mut byte, mut column) = (self.byte, self.column);
        while let Some(ch) = line.get(byte) {
            match ch {
                b' ' => column += 1,
                b'\t' => column += 4 - column % 4,
                _ => break,
            }
            byte += 1;
        }
        (byte, column - self.column)
    }
}

/// Source segments belonging to a paragraph, excluding each physical line's
/// container prefixes. A paragraph extent alone includes those prefixes on
/// continuation lines. Item padding comes from comrak, including ordered lists
/// and tabs; a missing container prefix leaves a lazy continuation's bytes alone.
pub(crate) fn paragraph_source_spans(doc: &Document, paragraph: Span) -> Option<Vec<Span>> {
    let arena = Arena::new();
    let mut opts = options(ParseMode::Document);
    // Task expansion replaces Item's padding metadata. The CommonMark item
    // parse retains it; checkbox bytes stay outside the supplied paragraph span.
    opts.extension.tasklist = false;
    let root = parse_document(&arena, &doc.source[doc.body_start..], &opts);
    let node = root.descendants().find(|node| {
        let data = node.data.borrow();
        if !matches!(data.value, NodeValue::Paragraph) {
            return false;
        }
        let p = data.sourcepos;
        let start = doc.lines[p.start.line - 1] + p.start.column - 1;
        let end = doc.lines[p.end.line - 1] + p.end.column;
        start <= paragraph.start && end == paragraph.end
    })?;
    let p = node.data.borrow().sourcepos;
    let mut parents: Vec<_> = node.ancestors().skip(1).collect();
    parents.reverse();
    let mut spans = vec![];
    for line in p.start.line..=p.end.line {
        let start = doc.lines[line - 1];
        let end = doc.source[start..]
            .find(['\r', '\n'])
            .map_or(doc.source.len(), |n| start + n)
            .min(paragraph.end);
        let mut cursor = PrefixCursor::default();
        let bytes = &doc.source.as_bytes()[start..end];
        for parent in &parents {
            let data = parent.data.borrow();
            match &data.value {
                NodeValue::BlockQuote => {
                    let (nonspace, indent) = cursor.nonspace(bytes);
                    if indent > 3 || bytes.get(nonspace) != Some(&b'>') {
                        break;
                    }
                    cursor.advance(bytes, indent + 1);
                    if matches!(bytes.get(cursor.byte), Some(b' ' | b'\t')) {
                        cursor.advance(bytes, 1);
                    }
                }
                NodeValue::Item(item) => {
                    let width = item.marker_offset + item.padding;
                    if data.sourcepos.start.line != line && cursor.nonspace(bytes).1 < width {
                        break;
                    }
                    cursor.advance(bytes, width);
                }
                _ => {}
            }
        }
        let content_start = (start + cursor.byte + usize::from(cursor.partial_tab))
            .max(paragraph.start)
            .min(end);
        spans.push(Span {
            start: content_start,
            end,
        });
    }
    Some(spans)
}

/// One stretch of a block's inline content, as the parser's node tree gives it.
/// It carries no source position: comrak's inline positions are not reliable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextRun {
    /// `text`, `code` or `html`.
    pub kind: String,
    pub text: String,
    /// Inside a strikethrough.
    pub struck: bool,
    /// Inside a strong node.
    pub strong: bool,
    /// The zero-based column, on a run of a `table_row` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cell: Option<usize>,
}

/// Whether `inspect` reports the text of a block of this kind.
fn shows_text(value: &NodeValue) -> bool {
    matches!(
        value,
        NodeValue::Paragraph | NodeValue::Heading(_) | NodeValue::TableRow(_)
    )
}

/// Append the runs below `node`. Adjacent text and line-break siblings are one
/// run; a run never crosses into or out of an inline element. Inline nesting is
/// bounded only by the source, so this walks rather than recurses.
fn collect_runs<'a>(node: &'a AstNode<'a>, cell: Option<usize>, out: &mut Vec<TextRun>) {
    let (mut struck, mut strong) = (0usize, 0usize);
    // Whether the previous sibling was text or a line break.
    let mut joins = false;
    for edge in node.traverse() {
        let (node, opens) = match edge {
            NodeEdge::Start(node) => (node, true),
            NodeEdge::End(node) => (node, false),
        };
        let data = node.data.borrow();
        let (kind, text) = match &data.value {
            NodeValue::Text(text) => ("text", text.to_string()),
            NodeValue::SoftBreak | NodeValue::LineBreak => ("text", "\n".into()),
            // comrak reads a line ending inside a span as a space but keeps a
            // CRLF's CR; a document holds no lone CR.
            NodeValue::Code(code) => ("code", code.literal.replace('\r', "")),
            NodeValue::HtmlInline(html) => ("html", html.clone()),
            value => {
                let depth = match value {
                    NodeValue::Strikethrough => Some(&mut struck),
                    NodeValue::Strong => Some(&mut strong),
                    _ => None,
                };
                if let Some(depth) = depth {
                    *depth = if opens { *depth + 1 } else { *depth - 1 };
                }
                joins = false;
                continue;
            }
        };
        if !opens {
            continue;
        }
        match out.last_mut() {
            Some(last) if joins && kind == "text" => last.text.push_str(&text),
            _ => out.push(TextRun {
                kind: kind.into(),
                text,
                struck: struck > 0,
                strong: strong > 0,
                cell,
            }),
        }
        joins = kind == "text";
    }
}

/// The runs of one paragraph, heading or table row.
fn block_runs<'a>(node: &'a AstNode<'a>) -> Vec<TextRun> {
    let mut runs = vec![];
    if matches!(node.data.borrow().value, NodeValue::TableRow(_)) {
        for (column, cell) in node.children().enumerate() {
            collect_runs(cell, Some(column), &mut runs);
        }
    } else {
        collect_runs(node, None, &mut runs);
    }
    runs
}

fn block_nodes<'a>(root: &'a AstNode<'a>) -> Vec<&'a AstNode<'a>> {
    root.descendants()
        .skip(1)
        .filter(|node| node.data.borrow().value.block())
        .collect()
}

/// Whether two parses list the same blocks in document order. A task box read
/// in one only (`- [ ]~~x~~`) leaves the same block, so both item kinds agree.
fn same_blocks<'a, 'b>(blocks: &[&'a AstNode<'a>], other: &[&'b AstNode<'b>]) -> bool {
    let kind = |value: &NodeValue| match value {
        NodeValue::TaskItem(_) => "item",
        value => value.xml_node_name(),
    };
    blocks.len() == other.len()
        && blocks
            .iter()
            .zip(other)
            .all(|(a, b)| kind(&a.data.borrow().value) == kind(&b.data.borrow().value))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Block {
    pub kind: String,
    /// Parser source extent; container prefixes inside this span are retained.
    pub span: Span,
    pub top_level: bool,
    /// The inline content of a paragraph, heading or table row in reading
    /// order, empty when it shows no text. Absent on every other kind, and on
    /// every block when the parse it comes from lists other blocks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_runs: Option<Vec<TextRun>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Section {
    pub level: u8,
    pub heading: Span,
    pub body: Span,
    pub whole: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Inspection {
    pub revision: String,
    pub blocks: Vec<Block>,
    pub sections: Vec<Section>,
    pub frontmatter: Vec<crate::yaml::Scalar>,
    pub diagnostics: Vec<Diagnostic>,
}

/// This spike reports source extents, not mutation-safe handles. No serializer
/// runs, and the caller retains the original bytes.
///
/// The blocks come from a parse without strikethrough and their text from a
/// second one with it, since the extension can turn an item into a task item.
pub fn inspect(source: &str) -> Inspection {
    let mut result = Inspection {
        revision: revision("document", "", source.as_bytes(), &[]),
        blocks: vec![],
        sections: vec![],
        frontmatter: vec![],
        diagnostics: vec![],
    };
    if source.contains('\r') && source.replace("\r\n", "").contains('\r') {
        result
            .diagnostics
            .push(unsupported("lone CR line endings are unsupported", None));
        return result;
    }
    // Inspection feeds its own parser, so it excludes the document mark here
    // and adds the offset back to each reported source span.
    let bom = if source.starts_with('\u{feff}') { 3 } else { 0 };
    let frontmatter = crate::yaml::recognize(source, bom);
    match frontmatter.fields {
        Ok(fields) => result.frontmatter = fields,
        Err(error) => result.diagnostics.push(error),
    }
    let offset = frontmatter.span.map_or(bom, |s| s.end);
    let input = &source[offset..];
    let arena = Arena::new();
    let root = parse_document(&arena, input, &options(ParseMode::Inspection));
    let shown = Arena::new();
    let shown = parse_document(&shown, input, &options(ParseMode::TextRuns));
    list_blocks(&mut result, source, offset, root, shown);
    result
}

/// Fill in the blocks and sections of `root`, the parse of `source` from
/// `offset`, with each block's runs read from `shown`, the same text parsed
/// with strikethrough.
fn list_blocks<'a, 'b>(
    result: &mut Inspection,
    source: &str,
    offset: usize,
    root: &'a AstNode<'a>,
    shown: &'b AstNode<'b>,
) {
    let mut starts = vec![0];
    starts.extend(source[offset..].match_indices('\n').map(|(i, _)| i + 1));
    let nodes = block_nodes(root);
    let shown = block_nodes(shown);
    let paired = same_blocks(&nodes, &shown);
    if !paired {
        result.diagnostics.push(unsupported(
            "the parse that reads strikethrough lists other blocks; no text_runs are reported",
            None,
        ));
    }
    for (index, node) in nodes.into_iter().enumerate() {
        let data = node.data.borrow();
        if !matches!(
            data.value,
            NodeValue::Paragraph
                | NodeValue::Heading(_)
                | NodeValue::CodeBlock(_)
                | NodeValue::HtmlBlock(_)
                | NodeValue::BlockQuote
                | NodeValue::List(_)
                | NodeValue::Item(_)
                | NodeValue::TaskItem(_)
                | NodeValue::Table(_)
                | NodeValue::TableRow(_)
                | NodeValue::ThematicBreak
        ) {
            continue;
        }
        let p = data.sourcepos;
        let span = p
            .start
            .line
            .checked_sub(1)
            .and_then(|line| starts.get(line))
            .zip(p.end.line.checked_sub(1).and_then(|line| starts.get(line)))
            .and_then(|(a, b)| {
                Some(Span {
                    start: offset + a + p.start.column.checked_sub(1)?,
                    end: offset + b + p.end.column,
                })
            });
        let Some(mut span) = span.filter(|s| s.slice(source).is_some()) else {
            result.diagnostics.push(unsupported(
                format!("invalid {} parser extent", data.value.xml_node_name()),
                None,
            ));
            continue;
        };
        let top_level = node
            .parent()
            .is_some_and(|parent| std::ptr::eq(parent, root));
        if top_level {
            let line_start = offset + starts[p.start.line - 1];
            if source[line_start..span.start]
                .bytes()
                .all(|b| matches!(b, b' ' | b'\t'))
            {
                span.start = line_start;
            }
        }
        result.blocks.push(Block {
            kind: data.value.xml_node_name().into(),
            span,
            top_level,
            text_runs: (paired && shows_text(&data.value)).then(|| block_runs(shown[index])),
        });
        if let NodeValue::Heading(ref h) = data.value
            && top_level
        {
            // Heading lines own their terminating newline; body starts after it.
            let end = source[span.end..]
                .find('\n')
                .map_or(source.len(), |n| span.end + n + 1);
            result.sections.push(Section {
                level: h.level,
                heading: span,
                body: Span {
                    start: end,
                    end: source.len(),
                },
                whole: Span {
                    start: span.start,
                    end: source.len(),
                },
            });
        }
    }
    for i in 0..result.sections.len() {
        if let Some(end) = result.sections[i + 1..]
            .iter()
            .find(|next| next.level <= result.sections[i].level)
            .map(|s| s.heading.start)
        {
            result.sections[i].body.end = end;
            result.sections[i].whole.end = end;
        }
    }
}

/// Source extents of every code span and code block in `text`, as comrak
/// parses it: a span from its opening backtick to its closing one, a block
/// as whole lines.
pub(crate) fn code_extents(text: &str) -> Vec<Span> {
    let lines = markers::line_starts(text);
    let arena = Arena::new();
    let options = options(ParseMode::Document);
    let root = parse_document(&arena, text, &options);
    let at = |line: usize, column: usize| lines[line - 1] + column - 1;
    root.descendants()
        .filter_map(|n| {
            let data = n.data.borrow();
            let p = data.sourcepos;
            match data.value {
                NodeValue::Code(_) => Some(Span {
                    start: at(p.start.line, p.start.column),
                    end: at(p.end.line, p.end.column) + 1,
                }),
                // Whole lines, as comrak reports them. Where it reports a nested
                // indented block short, an opening past that end is refused,
                // which is the safe side of the mistake.
                NodeValue::CodeBlock(_) => Some(Span {
                    start: lines[p.start.line - 1],
                    end: lines.get(p.end.line).map_or(text.len(), |next| next - 1),
                }),
                _ => None,
            }
        })
        .collect()
}

/// Byte offsets of the opening backtick of each code span that starts on
/// 1-based `line` and ends on the line after it, as comrak parses the whole
/// source. A position that does not hold a backtick is left out rather than
/// trusted.
pub(crate) fn wrapped_code_spans(source: &str, line: usize) -> Vec<usize> {
    let lines = markers::line_starts(source);
    let arena = Arena::new();
    let options = options(ParseMode::Document);
    let root = parse_document(&arena, source, &options);
    root.descendants()
        .filter_map(|n| {
            let data = n.data.borrow();
            let p = data.sourcepos;
            if !matches!(data.value, NodeValue::Code(_))
                || p.start.line != line
                || p.end.line != line + 1
            {
                return None;
            }
            let at = lines[p.start.line - 1] + p.start.column - 1;
            (source.as_bytes().get(at) == Some(&b'`')).then_some(at)
        })
        .collect()
}

/// The page a document renders to, raw HTML kept and every run of
/// whitespace collapsed to one space: two sources that differ only in where
/// a line breaks inside a paragraph give the same string. Each stay marker
/// is reduced to its id, so a digest refreshed for the moved break does not
/// count as a change.
pub(crate) fn page(doc: &Document) -> String {
    let mut spans: Vec<(Span, Option<&String>)> = doc
        .markers
        .iter()
        .map(|m| (m.lexical.span, m.lexical.id.as_ref()))
        .collect();
    spans.sort_by_key(|(s, _)| s.start);
    let mut source = String::with_capacity(doc.source.len());
    let mut at = 0;
    for (span, id) in spans {
        source.push_str(&doc.source[at..span.start]);
        source.push_str(&markers::format_bare(id.map_or("", |i| i.as_str())));
        at = span.end;
    }
    source.push_str(&doc.source[at..]);
    let arena = Arena::new();
    let mut options = options(ParseMode::Document);
    options.render.r#unsafe = true;
    let root = parse_document(&arena, &source, &options);
    let mut html = String::new();
    comrak::format_html(root, &options, &mut html).expect("writing to a String");
    html.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What [`page_less`] leaves where the marker was. The parser replaces a NUL in a
/// source, so no page holds one otherwise.
pub(crate) const REMOVED: &str = "\0";

/// The page of the file's own bytes as `mode` reads them, with the comment `dropped`
/// as [`REMOVED`]. It is looked for in the parsed tree, among the comments a browser
/// hides: anywhere else, an image's text included, the marker is text a reader sees,
/// so it stays. A change to the source could change how it parses.
pub(crate) fn page_less(doc: &Document, mode: ParseMode, dropped: &str) -> String {
    let arena = Arena::new();
    let mut options = options(mode);
    options.render.r#unsafe = true;
    let root = parse_document(&arena, &doc.source, &options);
    for node in root.descendants() {
        // An image shows the source of a comment in it, as its `alt`.
        let shown = || {
            let mut above = node.ancestors().skip(1);
            above.any(|n| matches!(n.data.borrow().value, NodeValue::Image(_)))
        };
        match &mut node.data.borrow_mut().value {
            NodeValue::HtmlBlock(html) => html.literal = less_comment(&html.literal, dropped),
            NodeValue::HtmlInline(html) if !shown() => *html = less_comment(html, dropped),
            _ => {}
        }
    }
    let mut html = String::new();
    comrak::format_html(root, &options, &mut html).expect("writing to a String");
    html
}

/// `html` with each comment that is exactly `dropped` as [`REMOVED`].
fn less_comment(html: &str, dropped: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(open) = rest.find("<!--") {
        let Some(len) = rest[open..].find("-->").map(|n| n + 3) else {
            break;
        };
        out.push_str(&rest[..open]);
        let comment = &rest[open..open + len];
        out.push_str(if comment == dropped { REMOVED } else { comment });
        rest = &rest[open + len..];
    }
    out + rest
}

/// The literal text of every code span, in order: whitespace inside a span
/// is content, which [`page`] collapses. comrak turns a line ending inside a
/// span into a space but keeps a CRLF's CR; a document holds no lone CR, so
/// dropping it gives the CommonMark reading.
pub(crate) fn code_texts(doc: &Document) -> Vec<String> {
    let arena = Arena::new();
    let options = options(ParseMode::Document);
    let root = parse_document(&arena, &doc.source, &options);
    root.descendants()
        .filter_map(|n| match &n.data.borrow().value {
            NodeValue::Code(code) => Some(code.literal.replace('\r', "")),
            _ => None,
        })
        .collect()
}

/// Whether `html`, one raw HTML node, is nothing but comments that end for a
/// browser where they end for the parser. A browser also ends one at `--!>`, and
/// at once when it opens with `<!-->` or `<!--->`.
fn only_comments(html: &str) -> bool {
    let space = |c: char| c.is_ascii_whitespace();
    let mut rest = html.trim_matches(space);
    while !rest.is_empty() {
        let Some((comment, after)) = rest
            .strip_prefix("<!--")
            .and_then(|open| open.split_once("-->"))
        else {
            return false;
        };
        let opening = &rest[4..];
        if opening.starts_with('>') || opening.starts_with("->") || comment.contains("--!>") {
            return false;
        }
        rest = after.trim_start_matches(space);
    }
    true
}

/// The first raw HTML of a document, read in `mode`, that is more than comments,
/// and an offset on its line. [`page_less`] reads the whole file as Markdown,
/// frontmatter included, and the document only its body, so both count.
pub(crate) fn raw_html(doc: &Document, mode: ParseMode) -> Option<(usize, String)> {
    raw_html_from(doc, 0, mode).or_else(|| raw_html_from(doc, doc.body_start, mode))
}

/// An inline position can be wrong, so where it does not hold the tag, the tag's
/// first line is looked for from the start of the block around it. Its first line
/// only: a container's prefix parts the lines of the source.
fn raw_html_from(doc: &Document, base: usize, mode: ParseMode) -> Option<(usize, String)> {
    let text = &doc.source[base..];
    let lines = markers::line_starts(text);
    let arena = Arena::new();
    let root = parse_document(&arena, text, &options(mode));
    let start = |line: usize| lines.get(line.saturating_sub(1)).copied().unwrap_or(0);
    root.descendants().find_map(|node| {
        let data = node.data.borrow();
        let at = data.sourcepos.start;
        let (offset, html) = match &data.value {
            NodeValue::HtmlBlock(html) => (start(at.line), &html.literal),
            NodeValue::HtmlInline(html) => {
                let own = start(at.line) + at.column.saturating_sub(1);
                let first = html.lines().next().unwrap_or("");
                let found = || {
                    let block = node
                        .ancestors()
                        .find(|n| n.data.borrow().value.block())
                        .map_or(0, |n| start(n.data.borrow().sourcepos.start.line));
                    let rest = &text[block..];
                    block + rest.find(first).unwrap_or(0)
                };
                let held = text.get(own..).is_some_and(|s| s.starts_with(first));
                (if held { own } else { found() }, html)
            }
            _ => return None,
        };
        (!only_comments(html)).then(|| (base + offset, html.clone()))
    })
}

/// Parse a rendered item on its own and return (item count, carrier offset).
pub(crate) fn standalone_item(text: &str) -> (usize, Option<usize>) {
    let arena = Arena::new();
    let options = options(ParseMode::Document);
    let root = parse_document(&arena, text, &options);
    let mut starts = vec![0];
    starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
    let lists: Vec<_> = root.children().collect();
    let [list] = lists.as_slice() else {
        return (lists.len().max(2), None);
    };
    if !matches!(list.data.borrow().value, NodeValue::List(_)) {
        return (0, None);
    }
    let items: Vec<_> = list.children().collect();
    let carrier = items.first().and_then(|item| {
        item.children()
            .filter(|c| matches!(c.data.borrow().value, NodeValue::Paragraph))
            .last()
            .map(|p| {
                let e = p.data.borrow().sourcepos.end;
                let end = starts[e.line - 1] + e.column;
                starts[e.line - 1]
                    + text[starts[e.line - 1]..end]
                        .trim_end_matches([' ', '\t'])
                        .len()
            })
    });
    (items.len(), carrier)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspection_keeps_tables_while_editing_uses_the_document_dialect() {
        let source = "| Key | Value |\n| --- | --- |\n| one | `two` |\n";
        let inspected = inspect(source);
        assert!(inspected.blocks.iter().any(|b| b.kind == "table"));
        let doc = Document::parse(source).unwrap();
        assert_eq!(doc.blocks.len(), 1);
        assert_eq!(doc.blocks[0].kind, "paragraph");
        assert!(!page(&doc).contains("<table"));
        assert_eq!(code_texts(&doc), ["two"]);
        let extent = code_extents(source);
        assert_eq!(extent.len(), 1);
        assert_eq!(&source[extent[0].start..extent[0].end], "`two`");
        let item = "- item\n\n  | Key | Value |\n  | --- | --- |\n  | one | two |";
        assert_eq!(standalone_item(item), (1, Some(item.len())));
    }

    /// Only a comment a browser hides is taken out of the page. In an image's text
    /// it is part of the `alt`, and every other comment stays with its digest.
    #[test]
    fn page_less_removes_the_comment_only_where_it_is_hidden() {
        let drop = "<!-- stay:dropID01 -->";
        let keep = "<!-- stay:keepID01 hash=sha256:000000000000 -->";
        let page = |src: String, mode| page_less(&Document::parse(&src).unwrap(), mode, drop);
        for mode in [ParseMode::Document, ParseMode::Gfm, ParseMode::GitHub] {
            assert_eq!(
                page(format!("a {drop} {keep}\n"), mode),
                format!("<p>a {REMOVED} {keep}</p>\n")
            );
            assert_eq!(
                page(format!("[a {drop}](/u) *{keep}*\n"), mode),
                format!("<p><a href=\"/u\">a {REMOVED}</a> <em>{keep}</em></p>\n")
            );
            for alt in [
                format!("![a {drop}](m.png)"),
                format!("![*a* [b {drop}](/u)](m.png)"),
            ] {
                let page = page(format!("{alt} {keep}\n"), mode);
                assert!(page.contains("&lt;!-- stay:dropID01 --&gt;"), "{page}");
                assert!(!page.contains(REMOVED) && page.contains(keep), "{page}");
            }
        }
    }

    #[test]
    fn link_targets_reports_every_link_form_and_keeps_repeats() {
        let body = "[a](notes/a.md) ![i](i.png) <https://example.com/angle> [r][ref]\n\
                    https://example.com/bare, then https://example.com/bare.\n\
                    mail who@example.com or see www.example.com/w!\n\
                    `https://example.com/span` <!-- https://example.com/comment -->\n\
                    [[wiki]]\n\n    https://example.com/block\n\n\
                    [ref]: https://example.com/a&amp;b\n";
        assert_eq!(
            link_targets(body),
            [
                "notes/a.md",
                "i.png",
                "https://example.com/angle",
                "https://example.com/a&b",
                "https://example.com/bare",
                "https://example.com/bare",
                "mailto:who@example.com",
                "http://www.example.com/w",
            ]
        );
    }

    #[test]
    fn link_targets_read_a_body_without_its_frontmatter() {
        let source =
            "\u{feff}---\nhome: https://example.com/front\n---\nhttps://example.com/body\n";
        let body = &source[crate::document::body_start(source)..];
        assert_eq!(link_targets(body), ["https://example.com/body"]);
    }

    #[test]
    fn link_targets_read_tables_as_paragraphs() {
        assert_eq!(
            link_targets("| Key | Link |\n| --- | --- |\n| one | https://example.com/row |\n"),
            ["https://example.com/row"]
        );
        // With `table` off, a bare URL written against a `|` is read with the
        // pipe, so respacing such a row lists the old reading.
        assert_eq!(
            link_targets("| one | https://example.com/tight|\n"),
            ["https://example.com/tight|"]
        );
    }
}

#[cfg(test)]
mod text_runs_tests;
