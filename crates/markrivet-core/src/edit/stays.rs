//! Marker repair: `drop_stay` removes one stay marker that addresses nothing, or
//! that duplicates another stay of the same unit, and `stamp_list` gives a list
//! the container stay it lacks, under the rule and at the place `stamp` uses.
//!
//! What a drop may take is decided by [`Repair::derive`] alone, for the plan and again for
//! the intent. The candidate is then compared with the preimage as a whole: its
//! bytes, every other marker, the structure, the rendered page and the typed
//! fields of the item that held the marker.
use super::*;
use crate::markdown::ParseMode;
use crate::schema::{self, Bound};

/// The readings a dropped stay must leave the page unchanged in: the dialect
/// Rivet writes, GitHub's, and GFM without what GitHub adds. Where footnotes are
/// read, `[^n]:` opens a definition whose next lines only continue it, and where
/// they are not, those lines are a paragraph that can become a table.
const READINGS: [(ParseMode, &str); 3] = [
    (ParseMode::Document, "the page read as CommonMark"),
    (ParseMode::GitHub, "the page read as GitHub shows it"),
    (
        ParseMode::Gfm,
        "the page read as GitHub Flavored Markdown without GitHub's additions",
    ),
];

/// What one drop removes, and the stay that names the unit afterwards.
struct Repair {
    marker: usize,
    /// The marker and the space it leaves behind.
    cut: Span,
    /// Absent for debris, which named no unit.
    keeps: Option<String>,
}

fn blank(text: &str) -> bool {
    text.bytes().all(|b| matches!(b, b' ' | b'\t'))
}

/// `text` with each run of ASCII whitespace as one space.
fn flat(text: &str) -> String {
    text.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
}

/// The text of the line holding `span`, before and after it.
fn around(doc: &Document, span: Span) -> (Span, &str, &str) {
    let line = doc.line_of(span.start);
    let line = Span {
        start: doc.lines[line],
        end: doc.line_end(line),
    };
    (
        line,
        &doc.source[line.start..span.start],
        &doc.source[span.end..line.end],
    )
}

/// The bytes a drop of the marker at `span` removes.
fn cut(doc: &Document, span: Span) -> Span {
    let (line, before, after) = around(doc, span);
    let gap_after = after.len() - after.trim_start_matches([' ', '\t']).len();
    if blank(before) && blank(after) {
        // Its whole line, with the line ending before it, so the unit it ends
        // keeps its own. The body's first line has none of its own to take.
        return match doc.line_of(span.start) {
            0 => Span {
                start: line.start,
                end: doc.after_line(span.end),
            },
            n => Span {
                start: doc.line_end(n - 1),
                end: line.end,
            },
        };
    }
    let kept = before.trim_end_matches([' ', '\t']);
    if !kept.is_empty() && kept.len() < before.len() {
        return Span {
            start: line.start + kept.len(),
            end: span.end,
        };
    }
    Span {
        start: span.start,
        end: span.end + gap_after,
    }
}

/// Whether `marker` alone is enough to address `unit`: no heading disputes its
/// id, which names exactly that unit, once. The index lists a target for every
/// marker that carries an id, and one for another heading's `{#id}`. A heading's
/// own `{#id}` may repeat its stay: the document model reads the pair as one.
fn stands(doc: &Document, marker: usize, unit: Target) -> bool {
    let Some(id) = &doc.markers[marker].lexical.id else {
        return false;
    };
    !doc.conflicted.contains(id) && doc.ids.get(id) == Some(&vec![unit])
}

/// The item of `list` whose own lines hold `span`, nested lines included.
fn item_holding(doc: &Document, list: usize, span: Span) -> Option<usize> {
    doc.lists[list]
        .items
        .iter()
        .position(|it| intent::contains(it.span, span))
}

impl Repair {
    fn derive(doc: &Document, id: &str) -> Result<Repair, Diagnostic> {
        check_write_blocker(doc)?;
        let mut carrying =
            (0..doc.markers.len()).filter(|&i| doc.markers[i].lexical.id.as_deref() == Some(id));
        let Some(marker) = carrying.next() else {
            return Err(err(
                ErrorCode::MissingSelector,
                format!("no live stay marker carries id {id}"),
            )
            .with_id(id));
        };
        let m = &doc.markers[marker];
        if let Attach::Block(b) = m.attach {
            check_definition_write(doc, Target::Block(b))?;
        }
        let span = m.lexical.span;
        let refuse = |code, message: String| Err(err(code, message).with_id(id).with_span(span));
        let claimed = doc
            .blocks
            .iter()
            .filter_map(|b| b.heading.as_ref())
            .any(|h| h.legacy_id.as_deref() == Some(id));
        if carrying.next().is_some() || claimed {
            return refuse(
                ErrorCode::DuplicateId,
                format!(
                    "id {id} is carried by more than this marker, so it would outlive the drop; \
                     only an id carried once is dropped"
                ),
            );
        }
        if doc
            .source
            .matches(&doc.source[span.start..span.end])
            .count()
            != 1
        {
            return refuse(
                ErrorCode::AmbiguousSelector,
                format!("the marker text of stay {id} occurs more than once in the file"),
            );
        }
        if !m.lexical.plain {
            return refuse(
                ErrorCode::UnsupportedSyntax,
                format!("stay {id} carries attributes beyond its id and one plain digest each"),
            );
        }
        let keeper = |from: &[usize], unit: Target| {
            from.iter()
                .copied()
                .find(|&other| other != marker && stands(doc, other, unit))
                .and_then(|other| doc.markers[other].lexical.id.clone())
        };
        let only = |kind: &str, at: usize| {
            refuse(
                ErrorCode::InvalidRequest,
                format!(
                    "stay {id} is the only stay that addresses the {kind} at line {}; \
                     drop_stay removes a duplicate or debris, never a unit's address",
                    doc.file_line(at)
                ),
            )
        };
        // Raw HTML can take the marker as its own text, show the spaces a page
        // collapses, or hide what follows, so no drop is judged beside any.
        let accept = |keeps: Option<String>| {
            let raw = READINGS.iter().find_map(|&(mode, page)| {
                markdown::raw_html(doc, mode).map(|(at, html)| (page, at, html))
            });
            let Some((page, at, html)) = raw else {
                if text_follows(doc, span) {
                    return refuse(
                        ErrorCode::UnsupportedSyntax,
                        format!(
                            "text follows stay {id} on its line; drop_stay takes a marker only \
                             from the end of a line, where the space it leaves shows nowhere"
                        ),
                    );
                }
                return Ok(Repair {
                    marker,
                    cut: cut(doc, span),
                    keeps,
                });
            };
            let shown: String = html.lines().next().unwrap_or("").chars().take(40).collect();
            refuse(
                ErrorCode::UnsupportedSyntax,
                format!(
                    "{page} holds raw HTML at line {} ({shown:?}), beside which Rivet cannot \
                     tell what a drop of stay {id} changes; a placeholder such as <id> in prose \
                     counts, and putting it in backticks clears it",
                    doc.file_line(at)
                ),
            )
        };
        let keeps = match m.attach {
            Attach::Orphan => None,
            Attach::Unaddressed => {
                if doc.blocks.iter().any(|b| intent::contains(b.span, span)) {
                    return refuse(
                        ErrorCode::UnsupportedSyntax,
                        format!(
                            "stay {id} sits inside a block and may address a nested item or a \
                             table row for another markstay reader"
                        ),
                    );
                }
                None
            }
            Attach::Malformed => unreachable!("a malformed marker has no id"),
            Attach::Item { list, item } => {
                let it = &doc.lists[list].items[item];
                match keeper(&it.markers, Target::Item { list, item }) {
                    Some(id) => Some(id),
                    None => return only("item", it.span.start),
                }
            }
            Attach::Block(b) => {
                let block = &doc.blocks[b];
                let Some(list) = block.list else {
                    let section = doc.sections.iter().position(|s| s.block == b);
                    let (kind, unit) = section.map_or(("block", Target::Block(b)), |s| {
                        ("section", Target::Section(s))
                    });
                    return match keeper(&block.markers, unit) {
                        Some(id) => accept(Some(id)),
                        None => only(kind, block.span.start),
                    };
                };
                // A stay typed into an item without a digest is no container.
                let containers: Vec<usize> = block
                    .markers
                    .iter()
                    .copied()
                    .filter(|&other| {
                        let other = &doc.markers[other].lexical;
                        other.hash.is_some() || item_holding(doc, list, other.span).is_none()
                    })
                    .collect();
                let container = keeper(&containers, Target::Block(b));
                let Some(item) = item_holding(doc, list, span) else {
                    return match container {
                        Some(id) => accept(Some(id)),
                        None => only("list", block.span.start),
                    };
                };
                let it = &doc.lists[list].items[item];
                let line = doc.file_line(it.span.start);
                let own = keeper(&it.markers, Target::Item { list, item });
                if m.lexical.hash.is_none() {
                    if own.is_none() {
                        let at = doc.line_of(span.start);
                        let nested = it.nested.iter().any(|&(a, z)| a <= at && at <= z);
                        let then = if nested {
                            "it was typed into a nested item, which can have no stay"
                        } else {
                            "adopt_stay makes it the item's"
                        };
                        return refuse(
                            ErrorCode::InvalidRequest,
                            format!("the item at line {line} has no stay beside {id}; {then}"),
                        );
                    }
                    own
                } else {
                    let (Some(_), Some(container)) = (&own, container) else {
                        let lacks = if own.is_none() { "item" } else { "list" };
                        return refuse(
                            ErrorCode::InvalidRequest,
                            format!(
                                "stay {id} is the list's, inside its item at line {line}, and \
                                 the {lacks} has no other stay that addresses it"
                            ),
                        );
                    };
                    if !shares_its_line(doc, span) {
                        return refuse(
                            ErrorCode::UnsupportedSyntax,
                            format!(
                                "stay {id} is the list's and stands alone on a line inside an \
                                 item, where removing the line can join what is either side"
                            ),
                        );
                    }
                    Some(container)
                }
            }
        };
        accept(keeps)
    }
}

/// Whether the line of the marker at `span` holds text: more than stay markers
/// and the marker that opens a list item.
fn shares_its_line(doc: &Document, span: Span) -> bool {
    let (line, _, _) = around(doc, span);
    !marker_only(&doc.strip_markers(line))
}

/// Whether anything but markers follows the marker at `span` on its line. Text
/// there would come to stand beside other text: two words join, or a reader takes
/// the pair for a link, a mention or an emoji.
fn text_follows(doc: &Document, span: Span) -> bool {
    let (line, _, _) = around(doc, span);
    let after = Span {
        start: span.end,
        end: line.end,
    };
    !blank(&doc.strip_markers(after))
}

/// Whether the page `html` goes on with other space, or with the end of its text
/// block, once the comments it starts with are passed. A space before it then shows
/// as nothing. A marker that a reading shows as text is no comment.
fn nothing_shows(html: &str) -> bool {
    let mut rest = html;
    while let Some((_, after)) = rest
        .strip_prefix("<!--")
        .and_then(|open| open.split_once("-->"))
    {
        rest = after;
    }
    rest.is_empty()
        || rest.starts_with(|c: char| c.is_ascii_whitespace())
        || ["</p>", "</li>"].iter().any(|end| rest.starts_with(end))
}

/// Plan a `drop_stay` op. The caller has checked the document guard.
pub(super) fn plan_drop(doc: &Document, id: &str) -> Result<Change, Diagnostic> {
    let repair = Repair::derive(doc, id)?;
    Ok(Change {
        splices: vec![Splice {
            span: repair.cut,
            text: String::new(),
        }],
        follow: repair.keeps.map(Follow::Id),
        expectation: Some(Expectation::DropStay(Box::new(DropIntent {
            id: id.to_string(),
            bindings: vec![],
        }))),
        ..Change::default()
    })
}

pub(crate) struct DropIntent {
    id: String,
    /// The file's bindings, whose typed fields must survive the drop.
    pub(super) bindings: Vec<Bound>,
}

impl DropIntent {
    pub(super) fn allowed(&self, doc: &Document) -> Result<Vec<Span>, Diagnostic> {
        Ok(vec![Repair::derive(doc, &self.id)?.cut])
    }

    pub(super) fn validate(&self, doc: &Document, splices: &[Splice]) -> Result<(), Diagnostic> {
        let cut = Repair::derive(doc, &self.id)?.cut;
        match splices {
            [one] if one.span == cut && one.text.is_empty() => Ok(()),
            _ => Err(err(
                ErrorCode::InvalidRequest,
                "drop_stay removes exactly the one marker its request names",
            )),
        }
    }

    /// The blocks around the marker skip `verify`'s byte comparison; `check`
    /// compares the whole candidate instead.
    pub(super) fn declare(&self, doc: &Document, change: &mut Change) -> Result<(), Diagnostic> {
        let repair = Repair::derive(doc, &self.id)?;
        let span = doc.markers[repair.marker].lexical.span;
        change.blocks.extend((0..doc.blocks.len()).filter(|&b| {
            doc.blocks[b].span.start < span.end && span.start < doc.blocks[b].region_end
        }));
        change.dropped = vec![self.id.clone()];
        Ok(())
    }

    pub(super) fn check(
        self,
        doc: &Document,
        c: &Document,
        map: &Mapper,
    ) -> Result<(), Diagnostic> {
        let repair = Repair::derive(doc, &self.id)?;
        let comparison = Comparison {
            doc,
            c,
            map,
            id: &self.id,
            repair: &repair,
        };
        let changed = comparison
            .bytes_and_markers()
            .or_else(|| comparison.structure())
            .or_else(|| comparison.identities())
            .or_else(|| comparison.fields(&self.bindings))
            .or_else(|| comparison.rendering());
        match changed {
            None => Ok(()),
            Some(what) => Err(err(
                ErrorCode::InvalidContent,
                format!("dropping stay {} would change {what}", self.id),
            )
            .with_id(self.id)),
        }
    }
}

/// The preimage against the candidate. Each check returns what else changed.
struct Comparison<'a> {
    doc: &'a Document,
    c: &'a Document,
    map: &'a Mapper,
    id: &'a str,
    repair: &'a Repair,
}

impl Comparison<'_> {
    fn at(&self, span: Span) -> Span {
        Span {
            start: self.map.map(span.start, true),
            end: self.map.map(span.end, false),
        }
    }

    fn marker(&self) -> Span {
        self.doc.markers[self.repair.marker].lexical.span
    }

    /// The candidate is the preimage without the cut, so no stored digest was
    /// rewritten either, and every other marker is where it was.
    fn bytes_and_markers(&self) -> Option<&'static str> {
        let (doc, c) = (self.doc, self.c);
        if c.markers.len() + 1 != doc.markers.len() {
            return Some("which markers are live");
        }
        let kept = (0..doc.markers.len()).filter(|&i| i != self.repair.marker);
        for (j, i) in kept.enumerate() {
            let (a, b) = (&doc.markers[i], &c.markers[j]);
            let (x, y) = (&a.lexical, &b.lexical);
            if y.span != self.at(x.span) || a.attach != b.attach {
                return Some("another marker");
            }
            // A digest is text wherever its marker is, so a unit whose digest moves
            // takes no drop: the page would have to be searched for it.
            if doc.marker_evidence(i).map(|e| e.0) != c.marker_evidence(j).map(|e| e.0) {
                return Some("the digest of a unit that keeps its stay");
            }
        }
        let cut = self.repair.cut;
        let kept = [&doc.source[..cut.start], &doc.source[cut.end..]];
        if kept.concat() != c.source {
            return Some("a byte outside the marker");
        }
        let lexical = |d: &Document| markers::scan(&d.source).ok();
        let (Some(before), Some(after)) = (lexical(doc), lexical(c)) else {
            return Some("how its markers scan");
        };
        let before: Vec<_> = before
            .into_iter()
            .filter(|m| m.span != self.marker())
            .map(|m| (self.at(m.span), m.id))
            .collect();
        let after: Vec<_> = after.into_iter().map(|m| (m.span, m.id)).collect();
        (before != after).then_some("marker text in code")
    }

    /// Blocks, lists, items and sections keep kind, extent and place.
    fn structure(&self) -> Option<&'static str> {
        let (doc, c) = (self.doc, self.c);
        let raw = self.marker().slice(&doc.source).expect("marker span");
        if doc.blocks.len() != c.blocks.len() || doc.lists.len() != c.lists.len() {
            return Some("the blocks around it");
        }
        for (a, b) in doc.blocks.iter().zip(&c.blocks) {
            if a.kind != b.kind || a.list != b.list || self.at(a.span) != b.span {
                return Some("the blocks around it");
            }
            let same = match (&a.heading, &b.heading) {
                (None, None) => true,
                (Some(x), Some(y)) => {
                    // A marker on the heading line is part of the title.
                    let title = if x.title_text.contains(raw) {
                        flat(&x.title_text.replace(raw, " ")) == flat(&y.title_text)
                    } else {
                        x.title_text == y.title_text
                    };
                    title
                        && x.level == y.level
                        && x.setext == y.setext
                        && x.legacy_id == y.legacy_id
                }
                _ => false,
            };
            if !same {
                return Some("a heading");
            }
        }
        for (a, b) in doc.lists.iter().zip(&c.lists) {
            if a.block != b.block
                || a.ordered != b.ordered
                || a.tight != b.tight
                || a.items.len() != b.items.len()
            {
                return Some("a list");
            }
            let same = a.items.iter().zip(&b.items).all(|(x, y)| {
                let symbol = |it: &crate::document::Item| it.checkbox.map(|b| b.checked);
                self.at(x.span) == y.span
                    && self.at(x.prefix) == y.prefix
                    && x.width == y.width
                    && x.nested.len() == y.nested.len()
                    && symbol(x) == symbol(y)
            });
            if !same {
                return Some("a list item");
            }
        }
        let sections = |d: &Document| -> Vec<_> {
            d.sections
                .iter()
                .map(|s| (s.block, s.level, s.parent))
                .collect()
        };
        if sections(doc) != sections(c) {
            return Some("the sections");
        }
        (self.nested(doc, Some(raw)) != self.nested(c, None)).then_some("the blocks around it")
    }

    /// Every block of `d`, nested ones too, as (kind, depth). A comment on a
    /// line of its own is a block, so the one holding only `dropped` is left out.
    fn nested(&self, d: &Document, dropped: Option<&str>) -> Vec<(&'static str, usize)> {
        let layout = markdown::block_layout(d);
        let depth = |mut at: usize| {
            let mut depth = 0;
            while let Some(parent) = layout[at].parent {
                at = parent;
                depth += 1;
            }
            depth
        };
        (0..layout.len())
            .filter(|&i| {
                layout[i].kind != "html_block"
                    || layout[i].span.slice(&d.source).map(str::trim) != dropped
            })
            .map(|i| (layout[i].kind, depth(i)))
            .collect()
    }

    fn identities(&self) -> Option<&'static str> {
        let (doc, c) = (self.doc, self.c);
        let mut ids = doc.ids.clone();
        ids.remove(self.id);
        if ids != c.ids || doc.conflicted != c.conflicted {
            return Some("what another id names");
        }
        // `doc` was located where it was read; a candidate never is, and a line
        // removed renumbers the lines after it.
        let held = |d: &Document, dropped: Option<Span>, at: &dyn Fn(Span) -> Span| {
            d.diagnostics
                .iter()
                .filter(|d| dropped.is_none() || d.span != dropped)
                .cloned()
                .map(|d| {
                    let mut d = d.unlocated();
                    d.span = d.span.map(at);
                    d.line = None;
                    d
                })
                .collect::<Vec<_>>()
        };
        let before = held(doc, Some(self.marker()), &|s| self.at(s));
        (before != held(c, None, &|s| s)).then_some("another diagnostic")
    }

    /// In every reading the page is the same without the one comment.
    fn rendering(&self) -> Option<&'static str> {
        READINGS
            .into_iter()
            .find(|&(mode, _)| !self.same_page(mode))
            .map(|(_, page)| page)
    }

    /// Whether the page is the same, byte for byte, but for the comment and the
    /// space around it, which may go entirely only where it shows as nothing.
    fn same_page(&self, mode: ParseMode) -> bool {
        let dropped = self.marker().slice(&self.doc.source).expect("marker span");
        let page = markdown::page_less(self.doc, mode, dropped);
        let after = markdown::page_less(self.c, mode, dropped);
        let mut parts = page.split(markdown::REMOVED);
        let (Some(left), Some(right), None) = (parts.next(), parts.next(), parts.next()) else {
            return false;
        };
        let (l, r) = (left.trim_ascii_end(), right.trim_ascii_start());
        let space = after.strip_prefix(l).and_then(|rest| rest.strip_suffix(r));
        let gap = l.len() < left.len() || r.len() < right.len();
        space.is_some_and(|space| {
            space.trim_ascii().is_empty()
                && (space.is_empty() != gap || (gap && (l.is_empty() || nothing_shows(r))))
        })
    }

    /// In every checkbox collection of the file the same items are members, and
    /// the one that held the marker reads the same fields.
    fn fields(&self, bindings: &[Bound]) -> Option<&'static str> {
        let (doc, c, span) = (self.doc, self.c, self.marker());
        let raw = span.slice(&doc.source).expect("marker span");
        for bound in bindings.iter().filter(|b| !b.is_file()) {
            let (before, after) = (schema::instance(doc, bound), schema::instance(c, bound));
            let (before, after) = match (before, after) {
                (Ok(None), Ok(None)) => continue,
                (Ok(Some(x)), Ok(Some(y))) => (x, y),
                (Err(x), Err(y)) if x.code == y.code => continue,
                _ => return Some("a collection's section"),
            };
            if before.section != after.section
                || before.members != after.members
                || before.items != after.items
            {
                return Some("a collection's items");
            }
            let holding = before
                .items
                .iter()
                .find(|&&(l, i)| intent::contains(doc.lists[l].items[i].span, span));
            let Some(&(l, i)) = holding else { continue };
            let read = |d: &Document| schema::discover(&d.item_content(l, i), &bound.schema);
            let same = match (read(doc), read(c)) {
                (Ok(x), Ok(y)) => {
                    x.len() == y.len()
                        && x.iter()
                            .all(|(name, v)| less_marker(v.as_ref(), y[name].as_ref(), raw))
                }
                (x, y) => x == y,
            };
            if !same {
                return Some("a typed field");
            }
        }
        None
    }
}

/// Whether a field reads `after` once the marker text `raw` is gone from
/// `before`. A marker after a labelled line is part of that field's value.
fn less_marker(before: Option<&Value>, after: Option<&Value>, raw: &str) -> bool {
    match (before, after) {
        (Some(Value::String(x)), y) if x.contains(raw) => {
            let left = flat(&x.replace(raw, " "));
            match y {
                None => left.is_empty(),
                Some(Value::String(y)) => left == flat(y),
                // A number or boolean, once nothing follows it.
                Some(y) => {
                    let y = y.to_string();
                    y == left
                }
            }
        }
        (Some(Value::Array(x)), Some(Value::Array(y))) => {
            let mut rest = y.iter();
            let each = x.iter().all(|x| {
                let gone = x
                    .as_str()
                    .is_some_and(|x| x.contains(raw) && flat(&x.replace(raw, " ")).is_empty());
                gone || less_marker(Some(x), rest.next(), raw)
            });
            each && rest.next().is_none()
        }
        (x, y) => x == y,
    }
}

pub(super) const LIST_NAMING: &str =
    "stamp_list.select names a direct item of the list, by id or position";

/// The stays that already address `list` as a whole. Every block stay it has
/// counts, one typed into a nested item or beside an item's own stay included,
/// but for `adoptable`: the markers [`hand_written_stay`] leaves to `adopt_stay`.
pub(super) fn container_stays(doc: &Document, list: usize, adoptable: &[usize]) -> Vec<String> {
    let mut stays = doc.blocks[doc.lists[list].block].markers.clone();
    stays.retain(|m| !adoptable.contains(m));
    doc.stay_ids(&stays)
}

/// Where a list's container stay goes, on a line after the list's last.
pub(super) fn container_marker(doc: &Document, list: usize, id: &str) -> (usize, String) {
    let marker = markers::format_plain(id, "hash", PLACEHOLDER);
    (
        doc.blocks[doc.lists[list].block].span.end,
        format!("{}{marker}", doc.newline),
    )
}

fn containers_of(doc: &Document, list: usize) -> Vec<String> {
    let carriers = Carriers::new(doc);
    let items = &doc.lists[list].items;
    let adoptable: Vec<usize> = (0..items.len())
        .filter(|&i| items[i].markers.is_empty())
        .filter_map(|i| hand_written_stay(&carriers, list, i))
        .flat_map(|(_, found)| found)
        .collect();
    container_stays(doc, list, &adoptable)
}

/// Refuse a list that some stay already names.
pub(super) fn lacks_container(doc: &Document, list: usize) -> Result<(), Diagnostic> {
    let Some(id) = containers_of(doc, list).into_iter().next() else {
        return Ok(());
    };
    let line = doc.file_line(doc.blocks[doc.lists[list].block].span.start);
    Err(err(
        ErrorCode::AlreadyExists,
        format!("stay {id} already names the list at line {line}"),
    )
    .with_id(id))
}

/// The minted stay names the selected list, and no other stay does.
pub(super) fn check_stamped(
    doc: &Document,
    c: &Document,
    map: &Mapper,
    list: usize,
    id: &str,
) -> Result<(), Diagnostic> {
    let start = map.map(doc.blocks[doc.lists[list].block].span.start, true);
    let placed = c
        .lists
        .iter()
        .position(|l| c.blocks[l.block].span.start == start)
        .is_some_and(|l| {
            c.ids.get(id) == Some(&vec![Target::Block(c.lists[l].block)])
                && containers_of(c, l) == [id]
        });
    placed.then_some(()).ok_or_else(|| {
        err(
            ErrorCode::InvalidContent,
            "the minted stay would not be the list's one container stay",
        )
    })
}

impl Planner<'_> {
    /// Plan a `stamp_list` op. The caller has checked the list's guard.
    pub(super) fn stamp_list(&mut self, list: usize) -> Result<Change, Diagnostic> {
        let doc = self.doc;
        lacks_container(doc, list)?;
        let id = self.mint();
        let (at, text) = container_marker(doc, list, &id);
        Ok(Change {
            splices: vec![Splice {
                span: Span { start: at, end: at },
                text,
            }],
            minted: vec![(
                id.clone(),
                "list",
                doc.blocks[doc.lists[list].block].span.start,
            )],
            follow: Some(Follow::Id(id.clone())),
            expectation: Some(Expectation::StampList { list, id }),
            ..Change::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = "# Head\n<!-- stay:hd000001 hash=sha256:000000000000 -->\n\n\
        - [ ] One. <!-- stay:hand0001 --> <!-- stay:it000001 subhash=sha256:000000000000 -->\n\
        - [ ] Two. <!-- stay:it000002 subhash=sha256:000000000000 -->\n\
        <!-- stay:li000001 hash=sha256:000000000000 -->\n";

    type Edit = Box<dyn Fn(&mut Document)>;

    fn check(edit: impl Fn(&mut Document)) -> Result<(), Diagnostic> {
        let doc = Document::parse(DOC).unwrap();
        let change = plan_drop(&doc, "hand0001").unwrap();
        let map = Mapper::new(&change.splices);
        let mut c = Document::parse(&apply(DOC, &change.splices)).unwrap();
        edit(&mut c);
        let intent = DropIntent {
            id: "hand0001".into(),
            bindings: vec![],
        };
        intent.check(&doc, &c, &map)
    }

    fn reparsed(change: impl Fn(&str) -> String) -> impl Fn(&mut Document) {
        move |c| *c = Document::parse(&change(&c.source)).unwrap()
    }

    /// The verifier, not the planner, refuses any candidate other than the
    /// preimage with the one marker cut out.
    #[test]
    fn only_the_cut_may_differ() {
        check(|_| {}).unwrap();
        let replace = |from: &'static str, to: &'static str| {
            reparsed(move |s| {
                assert_eq!(s.matches(from).count(), 1, "{from}");
                s.replace(from, to)
            })
        };
        let cases: Vec<(&str, Edit)> = vec![
            (
                "the marker is still there",
                Box::new(reparsed(|_| DOC.into())),
            ),
            ("a prose byte", Box::new(replace("Two.", "Two!"))),
            (
                "a line nothing shows",
                Box::new(reparsed(|s| format!("{s}\n"))),
            ),
            (
                "another id",
                Box::new(replace("stay:it000002", "stay:it000003")),
            ),
            (
                "a digest of a unit left alone",
                Box::new(replace(
                    "it000002 subhash=sha256:000000000000",
                    "it000002 subhash=sha256:000000000001",
                )),
            ),
            (
                "another marker gone",
                Box::new(replace(
                    " <!-- stay:it000001 subhash=sha256:000000000000 -->",
                    "",
                )),
            ),
            ("a block's extent", Box::new(|c| c.blocks[1].span.end -= 1)),
            (
                "a block's kind",
                Box::new(|c| c.blocks[1].kind = "paragraph"),
            ),
            ("a list's tightness", Box::new(|c| c.lists[0].tight = false)),
            (
                "an item's extent",
                Box::new(|c| c.lists[0].items[1].span.end -= 1),
            ),
            (
                "a section's parent",
                Box::new(|c| c.sections[0].parent = Some(0)),
            ),
            (
                "a marker's attachment",
                Box::new(|c| c.markers[1].attach = Attach::Block(1)),
            ),
            (
                "what an id names",
                Box::new(|c| {
                    c.ids.insert("it000002".into(), vec![Target::Block(1)]);
                }),
            ),
            (
                "a diagnostic",
                Box::new(|c| {
                    c.diagnostics.push(err(ErrorCode::OrphanMarker, "new"));
                }),
            ),
        ];
        for (what, edit) in cases {
            let e = check(edit).expect_err(what);
            assert_eq!(e.code, ErrorCode::InvalidContent, "{what}: {e:?}");
        }
    }

    /// The placement is refused unless it reads back as the selected list's stay.
    #[test]
    fn a_minted_container_must_read_back_as_its_lists_only_stay() {
        let src = "- One.\n- Two.\n\nText.\n\n- Other.\n";
        let doc = Document::parse(src).unwrap();
        let guard = doc.target_revision(Target::Block(0));
        let select = doc.position_of(Target::Item { list: 0, item: 0 }).unwrap();
        let op = Op::StampList { select, guard };
        let plan_one = || Planner::new(&doc).structural(&op).unwrap();
        let change = plan_one();
        let id = change.minted[0].0.clone();
        let map = Mapper::new(&change.splices);
        let check = |candidate: &str| {
            let c = Document::parse(candidate).unwrap();
            check_stamped(&doc, &c, &map, 0, &id)
        };
        let good = apply(src, &change.splices);
        check(&good).unwrap();
        let marker = format!("<!-- stay:{id} hash=sha256:000000000000 -->");
        for (what, bad) in [
            ("absent", src.to_string()),
            (
                "another block's",
                src.replace("Text.", &format!("Text. {marker}")),
            ),
            ("another list's", format!("{src}{marker}\n")),
            (
                "one of two",
                good.replace("\n\nText", "\n<!-- stay:listID01 -->\n\nText"),
            ),
        ] {
            let e = check(&bad).expect_err(what);
            assert_eq!(e.code, ErrorCode::InvalidContent, "{what}");
        }
        // Nor does the planning gate take another splice or another mint.
        let mut elsewhere = plan_one();
        elsewhere.splices[0].span = Span {
            start: src.len(),
            end: src.len(),
        };
        let mut twice = plan_one();
        twice.minted.push(("otherID1".into(), "list", 0));
        for change in [elsewhere, twice] {
            let e = edit_plan(&doc, change).unwrap_err();
            assert_eq!(e.code, ErrorCode::InvalidRequest, "{e:?}");
        }
    }

    fn edit_plan(doc: &Document, change: Change) -> Result<Outcome, Diagnostic> {
        super::super::plan(doc, vec![change])
    }

    #[test]
    fn a_field_may_lose_only_the_marker_text() {
        let raw = "<!-- stay:hand0001 -->";
        let s = |t: &str| Some(Value::String(t.replace('M', raw)));
        for (before, after, same) in [
            (s("none M"), s("none"), true),
            (s("a M b"), s("a b"), true),
            (s("M"), None, true),
            (s("3 M"), Some(Value::from(3)), true),
            (s("a"), s("a"), true),
            (s("a M"), s("b"), false),
            (s("a M"), None, false),
            (s("a"), None, false),
            (s("a  b"), s("a b"), false),
            (None, s("a"), false),
        ] {
            assert_eq!(
                less_marker(before.as_ref(), after.as_ref(), raw),
                same,
                "{before:?} {after:?}"
            );
        }
        let list = |v: &[&str]| {
            Some(Value::Array(
                v.iter()
                    .map(|t| Value::String(t.replace('M', raw)))
                    .collect(),
            ))
        };
        assert!(less_marker(
            list(&["a", "b M"]).as_ref(),
            list(&["a", "b"]).as_ref(),
            raw
        ));
        assert!(less_marker(
            list(&["a", "M"]).as_ref(),
            list(&["a"]).as_ref(),
            raw
        ));
        assert!(!less_marker(
            list(&["a", "b M"]).as_ref(),
            list(&["a"]).as_ref(),
            raw
        ));
        assert!(!less_marker(
            list(&["a"]).as_ref(),
            list(&["a", "b"]).as_ref(),
            raw
        ));
    }
}
