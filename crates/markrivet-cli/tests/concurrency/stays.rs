//! Marker repair under the lock and in commit mode.
use super::*;
use markrivet_core::Document;

const TWIN: &str = "<!-- stay:twinID01 subhash=sha256:000000000000 -->";

/// The first action item, committed with a second child stay beside its own.
fn twinned(name: &str) -> (Store, String) {
    let s = Store::new(name, "refuse");
    let id = s.items()[0].clone();
    let text = read(&s.root, WIDGETS);
    let own = format!("<!-- stay:{id} ");
    assert_eq!(text.matches(&own).count(), 1);
    std::fs::write(
        s.root.join(WIDGETS),
        text.replace(&own, &format!("{TWIN} {own}")),
    )
    .unwrap();
    s.git(&["commit", "-qam", "a second stay typed by hand"]);
    (s, id)
}

fn drop_request(s: &Store, id: &str) -> Value {
    let (code, out) = s.run("map", json!({"path": WIDGETS}), &[]);
    assert_eq!(code, 0, "{out}");
    json!({"path": WIDGETS, "id": id, "guard": out["revision"],
        "message": "drop a duplicate", "session": "test:stays"})
}

/// The ids of the first action item's own stays.
fn stays(s: &Store) -> Vec<String> {
    let doc = Document::parse(&read(&s.root, WIDGETS)).unwrap();
    doc.stay_ids(&doc.lists[0].items[0].markers)
}

#[test]
fn a_drop_commits_alone_with_attribution_and_no_delete_receipt() {
    let (s, id) = twinned("stays-commit");
    assert_eq!(stays(&s), ["twinID01", id.as_str()]);
    let head = s.head();
    let (code, out) = s.run("drop-stay", drop_request(&s, "twinID01"), &[]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out["commit"]["status"], "committed", "{out}");
    let sha = s.head();
    assert_eq!(s.since(&head), std::slice::from_ref(&sha));
    assert_eq!(s.changed(&sha), [WIDGETS]);
    let message = s.message(&sha);
    assert!(message.starts_with("drop a duplicate"), "{message}");
    assert!(!message.contains("Rivet-Delete"), "{message}");
    assert_eq!(s.receipts().last().unwrap()["session"], "test:stays");
    assert_eq!(stays(&s), [id]);
    assert!(s.records().is_empty() && s.clean());
}

/// Two writers that each read both stays and drop the other's survivor.
#[test]
fn two_drops_that_rely_on_each_other_leave_the_unit_one_stay() {
    let (s, id) = twinned("stays-race");
    let (first_request, second_request) = (drop_request(&s, "twinID01"), drop_request(&s, &id));
    let first = Pause::new(&s.root, "locked");
    let one = first.wait_for(s.spawn("drop-stay", &first_request, &[first.env()]));
    let second = Pause::new(&s.home.join("second"), "locked");
    let two = s.spawn("drop-stay", &second_request, &[second.env()]);
    wait_for_writer_lock(&s.root, &two);
    assert!(!second.dir.join("locked.reached").exists());
    first.release();
    committed_writer(one);
    let landed = read(&s.root, WIDGETS);
    let two = second.wait_for(two);
    second.release();
    stale_writer(two);
    assert_eq!(read(&s.root, WIDGETS), landed);
    assert_eq!(stays(&s), std::slice::from_ref(&id));
    // A fresh read does not help: the stay left is the item's only one.
    let (code, out) = s.run("drop-stay", drop_request(&s, &id), &[]);
    assert_eq!(code, 2, "{out}");
    assert_eq!(out["error"]["code"], "invalid_request", "{out}");
    assert_eq!(read(&s.root, WIDGETS), landed);
}
