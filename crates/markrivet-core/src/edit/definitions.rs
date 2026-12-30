//! Preserve run fragments across splices already authorized by edit intent.
use super::*;
use crate::document::Block;

fn marker_shape(doc: &Document, marker: &Marker) -> Vec<u8> {
    let lexical = &marker.lexical;
    let mut raw = doc.source.as_bytes()[lexical.span.start..lexical.span.end].to_vec();
    // Automatic evidence refresh changes values at their existing precision.
    // Every other marker byte, its liveness and attachment must be preserved.
    for value in [lexical.hash_value, lexical.subhash_value]
        .into_iter()
        .flatten()
    {
        raw[value.start..value.end].fill(b'0');
    }
    raw
}

fn run_covers(doc: &Document, span: Span) -> bool {
    let first = doc.blocks.partition_point(|b| b.span.end <= span.start);
    let mut covered: Vec<Span> = doc.blocks[first..]
        .iter()
        .take_while(|b| b.span.start < span.end)
        .filter(|b| b.kind == "definition_run")
        .map(|b| b.span)
        .chain(live_markers_in(doc, span).map(|m| m.lexical.span))
        .collect();
    covered.sort_by_key(|s| s.start);
    let mut at = span.start;
    for covered in covered {
        let start = covered.start.max(span.start);
        if start > at
            && !doc.source.as_bytes()[at..start]
                .iter()
                .all(u8::is_ascii_whitespace)
        {
            return false;
        }
        at = at.max(covered.end.min(span.end));
    }
    doc.source.as_bytes()[at..span.end]
        .iter()
        .all(u8::is_ascii_whitespace)
}

pub(super) fn survivors_intact(doc: &Document, c: &Document, block: &Block, map: &Mapper) -> bool {
    let mut at = block.span.start;
    let end = block.region_end;
    let mut pieces = vec![];
    for (splice, _) in &map.splices {
        if splice.end <= at || splice.start >= end {
            continue;
        }
        if splice.start > at {
            pieces.push(Span {
                start: at,
                end: splice.start,
            });
        }
        at = at.max(splice.end).min(end);
    }
    if at < end {
        pieces.push(Span { start: at, end });
    }
    pieces.into_iter().all(|before| {
        let after = Span {
            start: map.map(before.start, true),
            end: map.map(before.end, false),
        };
        let old: Vec<_> = live_markers_in(doc, before).collect();
        let new: Vec<_> = live_markers_in(c, after).collect();
        doc.strip_markers(before) == c.strip_markers(after)
            && run_covers(c, after)
            && old.len() == new.len()
            && old.into_iter().zip(new).all(|(old, new)| {
                let span = Span {
                    start: map.map(old.lexical.span.start, true),
                    end: map.map(old.lexical.span.end, false),
                };
                span == new.lexical.span
                    && marker_shape(doc, old) == marker_shape(c, new)
                    && match (old.attach, new.attach) {
                        (Attach::Block(b), Attach::Block(n)) => {
                            doc.blocks[b].kind == "definition_run"
                                && c.blocks[n].kind == "definition_run"
                        }
                        (old, new) => old == new,
                    }
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_runs_preserve_surviving_bytes_liveness_and_attachment() {
        let source = "[r]: /u\n<!-- stay:run hash=sha256:000000000000 -->\n[s]: /v\nB\n---\n";
        let doc = Document::parse(source).unwrap();
        let at = source.find("[s]:").unwrap();
        let splice = Splice {
            span: Span {
                start: at,
                end: source.len(),
            },
            text: String::new(),
        };
        let map = Mapper::new(&[splice]);
        for (text, valid) in [
            (source[..at].to_string(), true),
            (source[..at].replace("/u", "/z"), false),
            (source[..at].replace("stay:run", "stay:bad"), false),
            (source[..at].replace("000000000000", "111111111111"), true),
            (source[..at].replace("[r]:", "[r] "), false),
        ] {
            let candidate = Document::parse(&text).unwrap();
            assert_eq!(
                survivors_intact(&doc, &candidate, &doc.blocks[0], &map),
                valid,
                "{text}"
            );
        }
    }
}
