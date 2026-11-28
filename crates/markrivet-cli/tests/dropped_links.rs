//! `ops[n].dropped_links`: a write reports the link destinations it removed
//! (usage.md § Writing). It is a report only, so every case also states the
//! whole file the write leaves.
mod common;
use common::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const PATH: &str = "tracking/TRACKING_LINKS.md";

fn fixture(name: &str, source: &str) -> PathBuf {
    let root = project(name);
    std::fs::write(root.join(PATH), source).unwrap();
    root
}

fn section(path: &[&str]) -> Value {
    json!({"kind": "heading_path", "path": path})
}

fn id(id: &str) -> Value {
    json!({"kind": "id", "id": id})
}

/// The `index`th item of a section, which needs no stay.
fn item(heading: &str, index: u64) -> Value {
    json!({"kind": "position", "heading_path": [heading], "index": index})
}

fn guard(root: &Path, select: &Value) -> Value {
    let (code, out) = rivet(root, "get", json!({"path": PATH, "select": select}));
    assert_eq!(code, 0, "{out}");
    out["revision"].clone()
}

/// A `set` of the selected unit under its current guard.
fn set(root: &Path, select: Value, content: &str) -> Value {
    json!({"op": "set", "select": select, "guard": guard(root, &select), "content": content})
}

fn set_body(root: &Path, heading: &str, content: &str) -> Value {
    let mut op = set(root, section(&[heading]), content);
    op["part"] = json!("body");
    op
}

fn replace(root: &Path, heading: &str, old: &str, new: &str) -> Value {
    let select = section(&[heading]);
    json!({"op": "replace_in_section", "select": select, "guard": guard(root, &select),
           "old": old, "new": new})
}

fn delete(root: &Path, select: Value) -> Value {
    json!({"op": "delete", "select": select, "guard": guard(root, &select)})
}

/// A typed update of the first action under its current typed guard.
fn update(root: &Path, fields: Value) -> Value {
    let select = item("Action", 0);
    let (code, out) = rivet(root, "get", json!({"path": PATH, "select": select}));
    assert_eq!(code, 0, "{out}");
    json!({"op": "update_item", "collection": "actions", "select": select,
           "guard": out["typed"]["actions"]["revision"], "set": fields})
}

/// Write the batch and check the file it leaves; returns each op's list,
/// `null` where the field is absent.
fn write(root: &Path, ops: &[Value], expected: &str) -> Vec<Value> {
    let (code, out) = rivet(root, "write", json!({"path": PATH, "ops": ops}));
    assert_eq!(code, 0, "{out}");
    assert_eq!(read(root, PATH), expected);
    lists(&out)
}

fn lists(out: &Value) -> Vec<Value> {
    out["ops"]
        .as_array()
        .unwrap_or_else(|| panic!("no ops: {out}"))
        .iter()
        .map(|op| op.get("dropped_links").cloned().unwrap_or(Value::Null))
        .collect()
}

const FIVE: &str = "# Doc

## State

See [one](https://example.com/inline) and [two][r].
Also <https://example.com/angle> and https://example.com/bare.
![shot](img/shot.png)

[r]: https://example.com/ref

## Keep

Kept text.
";

const FIVE_GONE: &str = "# Doc

## State

Nothing linked.

## Keep

Kept text.
";

fn five() -> Value {
    json!([
        "https://example.com/inline",
        "https://example.com/ref",
        "https://example.com/angle",
        "https://example.com/bare",
        "img/shot.png"
    ])
}

#[test]
fn section_body_set_lists_every_link_form_in_first_occurrence_order() {
    let root = fixture("links-forms", FIVE);
    let op = set_body(&root, "State", "\nNothing linked.\n\n");
    assert_eq!(write(&root, &[op], FIVE_GONE), [five()]);
}

#[test]
fn a_destination_the_document_still_holds_is_not_listed() {
    let source = "---
home: https://example.com/front
---
# Doc

## State

[a](https://example.com/outside) and [b](https://example.com/inside).
https://example.com/reformatted and https://example.com/twice
and https://example.com/twice again.
`https://example.com/span` <!-- https://example.com/comment -->

```
https://example.com/block
```

## Keep

https://example.com/outside
";
    let expected = "---
home: https://example.com/front
---
# Doc

## State

https://example.com/inside
[a label](https://example.com/reformatted)
https://example.com/twice

## Keep

https://example.com/outside
";
    let root = fixture("links-kept", source);
    let op = set_body(
        &root,
        "State",
        "\nhttps://example.com/inside\n[a label](https://example.com/reformatted)\nhttps://example.com/twice\n\n",
    );
    assert_eq!(write(&root, &[op], expected), [Value::Null]);
    let select = json!({"kind": "frontmatter_key", "key": "home"});
    let op = set(&root, select, "none");
    let expected = expected.replace("home: https://example.com/front", "home: none");
    assert_eq!(write(&root, &[op], &expected), [Value::Null]);
}

#[test]
fn a_retargeted_link_lists_the_old_destination() {
    let source = "# Doc\n\n## State\n\nThe [plan](notes/old.md#a) is here.\n";
    let root = fixture("links-retarget", source);
    let op = replace(&root, "State", "old.md#a", "new.md#a");
    let expected = source.replace("old.md#a", "new.md#a");
    assert_eq!(write(&root, &[op], &expected), [json!(["notes/old.md#a"])]);
}

#[test]
fn a_removed_reference_definition_lists_its_url_from_another_section() {
    let source =
        "# Doc\n\n## Uses\n\nSee [the run][run].\n\n## Refs\n\n[run]: https://example.com/run\n";
    let root = fixture("links-definition", source);
    let op = set_body(&root, "Refs", "\nNone.\n");
    let expected = source.replace("[run]: https://example.com/run", "None.");
    assert_eq!(
        write(&root, &[op], &expected),
        [json!(["https://example.com/run"])]
    );
}

#[test]
fn changing_characters_inside_a_url_lists_the_old_url() {
    let source = "# Doc\n\n## State\n\nFix: https://example.com/pr/30 is open.\n";
    let root = fixture("links-inside", source);
    let op = replace(&root, "State", "pr/30", "pr/31");
    let expected = source.replace("pr/30", "pr/31");
    assert_eq!(
        write(&root, &[op], &expected),
        [json!(["https://example.com/pr/30"])]
    );
}

#[test]
fn paragraph_removal_and_item_title_and_block_sets_list_what_they_remove() {
    let source = "# Doc

## Old https://example.com/title

Remove https://example.com/paragraph now.

- one https://example.com/item
- two

Block https://example.com/block
<!-- stay:blockaaa -->
";
    let root = fixture("links-ops", source);
    let heading = "Old https://example.com/title";

    let select = section(&[heading]);
    let op = json!({"op": "remove_paragraph_in_section", "select": select,
        "guard": guard(&root, &select), "old": "Remove https://example.com/paragraph now."});
    let expected = source.replace("Remove https://example.com/paragraph now.", "");
    assert_eq!(
        write(&root, &[op], &expected),
        [json!(["https://example.com/paragraph"])]
    );

    let op = set(&root, item(heading, 0), "one");
    let expected = expected.replace("one https://example.com/item", "one");
    assert_eq!(
        write(&root, &[op], &expected),
        [json!(["https://example.com/item"])]
    );

    let op = set(&root, id("blockaaa"), "Block");
    let expected = expected.replace("Block https://example.com/block", "Block");
    assert_eq!(
        write(&root, &[op], &expected),
        [json!(["https://example.com/block"])]
    );

    let mut op = set(&root, section(&[heading]), "New");
    op["part"] = json!("title");
    let expected = expected.replace(heading, "New");
    assert_eq!(
        write(&root, &[op], &expected),
        [json!(["https://example.com/title"])]
    );
}

#[test]
fn update_item_lists_a_dropped_url_and_a_tick_alone_lists_nothing() {
    let source = "# Doc

## Action

- [ ] **Ship it.** See https://example.com/notes
      **Gate**: https://example.com/check passes.
";
    let root = fixture("links-update", source);
    let op = update(&root, json!({"done": true}));
    let ticked = source.replace("- [ ]", "- [x]");
    assert_eq!(write(&root, &[op], &ticked), [Value::Null]);
    let op = update(&root, json!({"gate": "the check passes."}));
    let expected = ticked.replace("https://example.com/check passes.", "the check passes.");
    assert_eq!(
        write(&root, &[op], &expected),
        [json!(["https://example.com/check"])]
    );
}

const BATCH: &str = "# Doc

## One

First https://example.com/one and https://example.com/shared here.

## Two

Second https://example.com/two and https://example.com/shared here.
";

#[test]
fn each_batch_op_lists_only_what_it_takes_an_occurrence_of() {
    let root = fixture("links-batch", BATCH);
    let ops = [
        replace(&root, "Two", "https://example.com/two and ", ""),
        replace(&root, "One", "https://example.com/one and ", ""),
    ];
    let expected = BATCH
        .replace("https://example.com/one and ", "")
        .replace("https://example.com/two and ", "");
    assert_eq!(
        write(&root, &ops, &expected),
        [
            json!(["https://example.com/two"]),
            json!(["https://example.com/one"])
        ]
    );
    // Each removes one of the last two copies, so both list it.
    let ops = [
        replace(&root, "One", "https://example.com/shared ", ""),
        replace(&root, "Two", "https://example.com/shared ", ""),
    ];
    let expected = expected.replace("https://example.com/shared ", "");
    let shared = json!(["https://example.com/shared"]);
    assert_eq!(write(&root, &ops, &expected), [shared.clone(), shared]);
}

/// The item delete needs a stay, which leaves with its item.
const DELETES: &str = "# Doc

## Items

- one https://example.com/item <!-- stay:itemaaaa subhash=sha256:000000000000 -->
- two

## Gone

https://example.com/section

## Rest

Block https://example.com/block
<!-- stay:blockaaa -->

Edit https://example.com/edited here.
";

#[test]
fn a_delete_never_carries_the_field() {
    let root = fixture("links-delete", DELETES);
    let op = delete(&root, id("itemaaaa"));
    let expected = DELETES.replace(
        "- one https://example.com/item <!-- stay:itemaaaa subhash=sha256:000000000000 -->\n",
        "",
    );
    assert_eq!(write(&root, &[op], &expected), [Value::Null]);

    let op = delete(&root, section(&["Gone"]));
    let expected = expected.replace("## Gone\n\nhttps://example.com/section\n\n", "");
    assert_eq!(write(&root, &[op], &expected), [Value::Null]);

    let op = delete(&root, id("blockaaa"));
    let expected = expected.replace(
        "Block https://example.com/block\n<!-- stay:blockaaa -->\n\n",
        "",
    );
    assert_eq!(write(&root, &[op], &expected), [Value::Null]);
}

#[test]
fn a_link_only_the_delete_removed_is_not_attributed_to_the_set_beside_it() {
    let root = fixture("links-delete-batch", DELETES);
    let ops = [
        delete(&root, section(&["Gone"])),
        set(&root, item("Items", 1), "two https://example.com/added"),
        replace(&root, "Rest", "https://example.com/edited ", ""),
    ];
    let expected = DELETES
        .replace("- two", "- two https://example.com/added")
        .replace("https://example.com/edited ", "")
        .replace("## Gone\n\nhttps://example.com/section\n\n", "");
    assert_eq!(
        write(&root, &ops, &expected),
        [
            Value::Null,
            Value::Null,
            json!(["https://example.com/edited"])
        ]
    );
}

#[test]
fn a_delete_beside_an_equal_string_replace_lists_nothing() {
    let root = fixture("links-delete-noop", DELETES);
    let ops = [
        delete(&root, section(&["Gone"])),
        replace(
            &root,
            "Rest",
            "https://example.com/edited",
            "https://example.com/edited",
        ),
    ];
    let expected = DELETES.replace("## Gone\n\nhttps://example.com/section\n\n", "");
    assert_eq!(write(&root, &ops, &expected), [Value::Null, Value::Null]);
}

#[test]
fn preview_reports_the_same_list_and_changes_nothing() {
    let root = fixture("links-preview", FIVE);
    let op = set_body(&root, "State", "\nNothing linked.\n\n");
    let (code, out) = rivet(
        &root,
        "write",
        json!({"path": PATH, "preview": true, "ops": [op]}),
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(out["status"], "preview", "{out}");
    assert_eq!(lists(&out), [five()]);
    assert_eq!(read(&root, PATH), FIVE);
}

#[test]
fn a_refused_write_reports_nothing_and_changes_nothing() {
    let source = "# Doc\n\n## State\n\nhttps://example.com/kept\n<!-- stay:blockaaa -->\n";
    let root = fixture("links-refused", source);
    let good = set_body(&root, "State", "\nGone.\n");
    let mut stale = good.clone();
    stale["guard"] = json!("rivet:v1:section:00000000000000000000000000000000");
    for (op, error) in [(stale, "guard_conflict"), (good, "invalid_content")] {
        let (code, out) = rivet(&root, "write", json!({"path": PATH, "ops": [op]}));
        assert_eq!(code, 2, "{out}");
        assert_eq!(out["error"]["code"], error, "{out}");
        assert!(out.get("ops").is_none(), "{out}");
        assert_eq!(read(&root, PATH), source);
    }
}

#[test]
fn an_unchanged_write_has_no_field() {
    let root = fixture("links-unchanged", BATCH);
    let op = replace(
        &root,
        "One",
        "https://example.com/one",
        "https://example.com/one",
    );
    let (code, out) = rivet(&root, "write", json!({"path": PATH, "ops": [op]}));
    assert_eq!(code, 0, "{out}");
    assert_eq!(out["status"], "unchanged", "{out}");
    assert_eq!(lists(&out), [Value::Null]);
    assert_eq!(read(&root, PATH), BATCH);
}

#[test]
fn an_insert_that_retargets_a_reference_lists_the_old_destination_alone() {
    let source = "# Doc

## Early

Text.

## Uses

See [the run][run] and this.

[run]: https://example.com/old
";
    let expected = "# Doc

## Early

Text.

### New

[run]: https://example.com/new

## Uses

See [the run][run] and that.

[run]: https://example.com/old
";
    let root = fixture("links-insert", source);
    let early = section(&["Early"]);
    let ops = [
        json!({"op": "insert", "select": early, "position": "end", "guard": guard(&root, &early),
               "content": "### New\n\n[run]: https://example.com/new"}),
        replace(&root, "Uses", "this", "that"),
    ];
    assert_eq!(
        write(&root, &ops, expected),
        [json!(["https://example.com/old"]), Value::Null]
    );
}

#[test]
fn dropped_stays_and_dropped_links_are_reported_together() {
    let source = "# Doc\n\n## State\n\nhttps://example.com/gone\n<!-- stay:blockaaa -->\n";
    let root = fixture("links-and-stays", source);
    let mut op = set_body(&root, "State", "\nGone.\n");
    op["allow_drop"] = json!(true);
    let (code, out) = rivet(&root, "write", json!({"path": PATH, "ops": [op]}));
    assert_eq!(code, 0, "{out}");
    assert_eq!(out["ops"][0]["dropped"], json!(["blockaaa"]), "{out}");
    assert_eq!(lists(&out), [json!(["https://example.com/gone"])]);
    assert_eq!(read(&root, PATH), "# Doc\n\n## State\n\nGone.\n");
}

#[test]
fn the_documented_example_reports_as_written() {
    let usage = include_str!("../../../docs/usage.md")
        .split("For example, where the `State` section reads")
        .nth(1)
        .unwrap();
    let block = |n: usize| -> Value {
        let text = usage.split("```json\n").nth(n).unwrap();
        serde_json::from_str(text.split("\n```").next().unwrap()).unwrap()
    };
    let (mut op, answer) = (block(1), block(2));
    let source = "## State\n\nFix waits on https://example.com/pr/30.\n";
    let root = fixture("links-usage", source);
    op["guard"] = guard(&root, &op["select"]);
    let lists = write(&root, &[op], "## State\n\nFix landed.\n");
    assert_eq!(lists, [answer["ops"][0]["dropped_links"].clone()]);
}
