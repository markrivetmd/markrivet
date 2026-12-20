//! Marker repair: `stamp_list` gives a list the container stay it lacks, under the
//! rule and at the place `stamp` uses.
use super::*;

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
}
