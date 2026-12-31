---
name: markrivet
description: Use before you change any Markdown file in a markrivet project, a directory tree with a `.rivet/` folder at its root, and whenever other agents or people change the same Markdown file, such as a plan, tracker, log, handover or knowledge bundle. Such changes go through the markrivet CLI, which refuses a write planned against a stale read, never through Edit, Write, apply_patch or a shell redirect. Covers reading guards, recovering from `guard_conflict`, typed checkbox lists, and the frontmatter of Open Knowledge Format (OKF) concepts (`generated.at`, `verified`, `stale_after`).
license: MIT
metadata:
  version: "0.1.0"
---

# Write shared Markdown through markrivet

markrivet applies small writes to ordinary Markdown files. Each write names a
guard: the revision of exactly the part of the file that it replaces. If another
writer changed that part after you read it, markrivet refuses the write with
`guard_conflict` and does not change the file. Changes to other parts of the
same file still apply. An Edit or a whole-file write has no such check: it
overwrites a change that another agent made after your read.

The command is `markrivet`. `markrivet --help` lists the commands. The full
contract is [docs/usage.md](https://github.com/markrivetmd/markrivet/blob/master/docs/usage.md).
If `markrivet` is not on `PATH`, tell the user and stop. Do not edit the file
another way. It runs on Linux and on macOS (Apple silicon), not on Windows.

## When to use it

- The file is in a markrivet project. A command that reads or writes project
  files finds the project by walking up from the current directory to a
  `.rivet/` folder. Outside a
  project, a command refuses with `not_found` and the text `no .rivet
  directory`.
- The user says that other agents or people change the file at the same time.
  If the file is not in a project yet, ask the user before you run
  `markrivet --root <dir> init`. That command creates only `<dir>/.rivet/`, with
  a `schemas/` folder and a `.gitignore` inside it.

## Rules

1. **Never change a file in a markrivet project with another tool.** Do not use
   Edit, Write, apply_patch, `sed -i`, a shell redirect or a script on it. Add a
   new Markdown file with `markrivet create`, not Write. Reading
   it with Read or `cat` is safe. If markrivet refuses the change that you need,
   tell the user what it refused and why. Do not fall back to another tool.
2. **Read before you write.** Get the guard from `map`, `find`, `get` or `query`,
   or from the response to your previous write. A guard is valid for one unit
   only.
3. **Copy guards and selectors exactly.** Copy each `revision` and `select` value
   from a response. Never make up a revision or change one.
4. **On `guard_conflict`, read again.** Another writer changed the unit. Find
   it again (see [Recover from a conflict](#recover-from-a-conflict)), see what
   changed, and decide whether your change still
   applies. Then write again with the new guard, and keep the other writer's
   change. Do not repeat the refused write with the old guard. Do not copy the
   `current` revision from the error into a retry without a new read: your
   content was planned against the old text.
5. **On exit status 3, read before you retry.** A response with `durable: false`
   or status `uncertain`, or one that is missing because stdout could not be
   written, means that the write may have landed. Read the unit and check before
   you do anything else.
6. **Change the smallest unit.** Change an item, not its section. Change one
   frontmatter key, not the frontmatter block. Put the changes to one file that
   belong together in one `write` batch. `add_key_yaml` and `set_key_yaml`
   are batch-only: send them inside `write.ops`, including for a single
   operation.
7. **Read what the response reports.** `dropped` lists stays that a write removed.
   For every write but `delete`, `ops[n].dropped_links` lists link destinations
   that the file no longer holds. `dangling_citations` lists other places that
   still mention a removed stay. Restore what you did not mean to remove, and
   tell the user about each dangling mention.

## Protocol

Each command except `init` reads one JSON object and prints one JSON
object on stdout. Paths in a request are relative to the project root, the directory that
holds `.rivet/`, and spelled as the files are stored: on a case-insensitive volume a path in
another case is refused with `path_rejected`, so copy names from `map`, `find` or a listing.
For a small request, pass one argument in single quotes:

```sh
markrivet get --request-json '{"path": "docs/plan.md", "select": {"kind": "heading_path", "path": ["Status"]}}'
```

- Keep the JSON on one line. Write a line break inside a JSON string as `\n`.
- For a single quote inside the JSON, end the shell quote, add an escaped
  quote and open it again: `'\''`. For example, `"it'\''s"` reaches markrivet
  as `"it's"`.
- For complex content, quotes or large requests, write a UTF-8 JSON file with
  the tool's file writer in a scratch directory outside the project, then run
  `markrivet get --request /path/to/request.json`. The filename resolves from
  the current directory, independently of `--root`. This avoids shell quoting
  of JSON content. Keep document paths inside the JSON relative to the project.
- Use only one request option. Stdin remains the default; `--request -`
  explicitly selects it. File and inline forms refuse any bytes on redirected
  stdin, even whitespace. With an open pipe they wait for a byte or EOF; pass
  `< /dev/null` if the enclosing tool leaves stdin open. A terminal is not read.
- All sources share the 16 MiB byte limit (100 MiB for `verify-delete`). Inline
  JSON also faces operating system argument limits; use a file for large input.
- Do not use a heredoc (`<<'EOF'`) or `echo`. Some agent tools refuse a
  heredoc that holds `{"`, or ask the user about each one, and `echo` changes
  backslashes in some shells. These request options work in `sh` too.

| Exit | `status` | Meaning |
| --- | --- | --- |
| 0 | `read`, `applied`, `unchanged`, `preview` | Done. |
| 1 | `invalid` | The request is wrong. Fix it. |
| 2 | `refused` | Nothing changed. `error.code` says why, for example `guard_conflict`. On `pending_unresolved`, an earlier write's commit is unsettled: tell the user and stop. |
| 3 | `applied` with `durable: false`, `uncertain` or `pending` | The write may have landed. Read first. |

On `target_not_regular`, the write target became a special file after path
confinement. Nothing was replaced; restore the regular document before retrying.
Recovery reports the condition through its existing `repair_required` result.

`move` and `archive-copy` refuse when the destination reads any checkbox in the
transferred item or section differently, including nested, quoted and unstayed
tasks. A reference definition outside the unit can cause this. The refusal is
`move_refused` with `move_reason: "unit_matches"` for a move, or
`archive_copy_refused` for a copy; both documents keep their bytes. Read the
diagnostic and resolve the reference context before retrying.

A stay directly under a run of top-level link reference definitions names the
whole run (`definition_run`, markstay v1.13). It is readable and evidence-refreshable;
writes through it refuse with `unsupported_syntax`, including ones that used to
edit the preceding block. To edit that block, move the marker directly under it
by hand, read again and retry. A block `set` to definitions alone remains
`invalid_content`; a block delete before unguarded definitions remains refused.
Lists keep their original source extents, digests and native guards. Definitions
that are indented after marker-only lines keep baseline ownership; only an
unindented definition starts a run or joins across a marker. Directly following
indented lines remain in the run. An unindented definition directly below an
indented one immediately after a run's marker also stays outside the run. A stay
directly below those definitions names that earlier run, whose span and digest
omit them. Setext titles and
heading paths omit consumed definition prefixes that start unindented; an indented
definition prefix after a marker stays in the title and path.
Runs stop at original section boundaries, so their stays can have different
digests in other markstay tools. Original list guard aliases retain their deletion-citation protection.

An internal receipt log that opens as a special file is refused with
`path_rejected`. Recovery reports `receipt_failed` and keeps its pending record;
restore the regular log before retrying recovery.

## Read

| Command | Request | Gives |
| --- | --- | --- |
| `map` | `{"path"}`, and `"items": true` for list items | The outline: sections, lists and stamped blocks with `id`, `line` and `revision`; frontmatter keys; bound collections and their revisions. Never content. |
| `find` | `{"text", "path"}` (`path` is optional) | Each unit that holds the literal text, with a `select`, its native guard in `revision` and, for a typed item, the guard for `update-item` in `typed.<collection>`. |
| `get` | `{"path", "select"}` | One unit: its exact `text`, its guard in `revision`, and for an item the `content` that `set` takes and, per collection, the guard for `update-item` in `typed.<collection>.revision`. |
| `query` | `{"collection", "where"}`, where `where` is a list such as `[{"field": "done", "op": "eq", "value": false}]` | Typed items across files with their typed guard in `revision`: a checkbox item also has `select`, a file record only its `path`. Only for a collection that `.rivet/project.json` binds. |
| `locate` | `{"collections", "ids"}`, two lists of names | For each stay id, the `path` and `line` of the unit that carries it, its `kind` and whether it is `archived`, or a `problem`: `dangling` or `ambiguous`. It gives no guard: `get` the unit before you write. If `unread` is not empty, a file or directory was not read and the answers may be incomplete. |
| `inspect` | `{"source"}`, Markdown text; needs no project | The parser's blocks. A paragraph, heading or table row has `text_runs`: the text it shows, with `struck` and `strong`. Use it to tell whether text is struck through. Its spans are not write targets. |

Selectors:

| Selector | Names |
| --- | --- |
| `{"kind": "id", "id": "..."}` | The unit whose stay marker (`<!-- stay:... -->`) has this id. |
| `{"kind": "heading_path", "path": ["Plan", "Status"]}` | The section whose heading titles end with this path. |
| `{"kind": "position", "heading_path": ["Action"], "index": 0}` | A list item by its place in a section. Copy it from `map` with `items`, `find` or `query`. |
| `{"kind": "frontmatter_key", "key": "status"}` | One top-level frontmatter key. |

## Write

Each write below is a command of its own. Put the op's fields beside `path`.

| Change | Command and fields | Guard |
| --- | --- | --- |
| Replace an item, a block, a section body (`"part": "body"`) or a heading title (`"part": "title"`) | `set`: `select`, `content` | The unit's `revision` |
| Add paragraphs or a list at the end of a section's own text | `append`: `select`, `content` | The section's `revision` |
| Change one exact phrase in a section's own text | `replace-in-section`: `select`, `old`, `new` | The section's `revision` |
| Add a child section (`content` starts with a heading one level deeper), or an item to a stamped list | `insert`: `select`, `position` (`start` or `end`), `content` | The section's or list's `revision` |
| Delete a stamped unit by id, or a section by `heading_path` (a position is refused) | `delete`: `select` | The unit's `revision` |
| Change fields of a typed checkbox item, for example tick it | `update-item`: `collection`, `id` or `select`, `set` | The typed guard: `typed.<collection>` from `find`, `typed.<collection>.revision` from `get`, or `revision` from `query` |
| Change fields of a file record | `update-item`: `collection`, `set`, optional `append`; no `id` or `select` (`path` names the record) | The record `revision` from `query` or `map` |
| Add a typed checkbox item (not a file record) | `insert-item`: `collection`, `position`, `fields` | The collection's `revision` from `map` |
| Change a frontmatter scalar | `set`: `select` with `frontmatter_key`, `content` | The key's `revision` from `get` |
| Add a frontmatter key with a scalar value | `add-key`: `key`, `value` | The document `revision` from `map` |
| Change one field of a frontmatter mapping | `set-key-field`: `key_path` (two keys), `value` | The parent key's `revision` from `get` |
| Change several existing scalar fields of one mapping | `set-key-fields`: `key`, `fields` (a nonempty list of `{field, value}` pairs) | The parent key's `revision` from `get` |
| Add an entry to a list of mappings | `append-key-item`: `key`, `item` | The key's `revision`, or the document `revision` if the key is absent |
| Remove a stay marker that names nothing, or that duplicates another stay of the same unit | `drop-stay`: `id`. It must be the only op of its write. It refuses a marker with text after it on its line, and any file with raw HTML besides comments | The document `revision` from `map` |
| Give a list without a stay of its own one, for example to `insert` into it | `stamp-list`: `select`, any item of the list by id or position | The list's `revision` from `map` |
| Add a new Markdown file | `create`: `content`, optional `"stamp": true` | None. It refuses with `already_exists` if the file exists, so it never replaces one, and with `not_found` if its directory does not exist. On an exFAT volume on macOS it always refuses: tell the user. |

`set-key-fields` changes only existing immediate scalar fields of one mapping.
Key and field names are literal. A missing parent or field returns
`missing_selector`; an empty list or duplicate field name returns
`invalid_request`. A refusal on any field changes nothing.

A key whose value is a block scalar (`key: |` or `key: >` with indented lines
under it) can be read but not changed or removed: such a write returns
`unsupported_syntax`. Other keys of the file can still be changed. If that
value must change, tell the user that it must first be written as one quoted
line, and stop.

To change several units of one file in one step, send `write` with
`{"path", "ops": [...]}`. Each op names its `op` in snake case (`update_item`,
`set_key_field`, `set_key_fields`) and carries its own guard. markrivet checks
all guards against one read of the file and applies all ops or none. Ops that
touch the same unit or overlap are refused, such as a `set` of a section body and an edit to an
item of that section. The whole frontmatter counts as one unit, so a batch
holds at most one frontmatter op. An op that adds or deletes a list item
excludes every other op on that list, so put other changes to that list in a
separate write.
`"preview": true` checks a write and changes nothing.

Deleting the only item of a list is stricter: the `delete` also takes
`"list": {"guard": "<list revision>"}`, must be the only op of its write, and
applies only in a project whose `.rivet/project.json` sets `"git": {"commit":
"per-write", "on_dirty": "refuse"}`, to a file with no uncommitted change.
Without `list`, or beside another op, it is refused with `invalid_request`; in
another project or on a changed file, with `commit_refused`. A preview works
anywhere. Tell
the user rather than working around it.

Most successful writes return the changed unit's next guard in
`ops[n].revision`, so you can write that unit again without a new read. A
`delete` and an `insert` without `"stamp": true` return none, and a stamped
`insert` returns the new unit's guard, not its parent's. A typed `insert-item`
also returns `collection_revision` for the next insert. When a write returns no
guard for the unit you want next, read it again. Every write also returns the
new document `revision`.

Example: tick a typed item and add a log entry in one batch:

```sh
markrivet write --request-json '{"path": "docs/plan.md", "ops": [{"op": "update_item", "collection": "actions", "select": {"kind": "position", "heading_path": ["Plan", "Action"], "index": 1}, "guard": "<typed guard>", "set": {"done": true}}, {"op": "insert", "select": {"kind": "heading_path", "path": ["Log"]}, "position": "start", "guard": "<Log section revision>", "content": "### 2026-09-05: fixtures refreshed\n\nRegenerated from the seed."}]}'
```

## Recover from a conflict

```json
{"ok": false, "status": "refused",
 "error": {"code": "guard_conflict", "message": "op 0: target changed since the guard was read"}}
```

1. Find the unit again.
   - Named by id or heading path, or a frontmatter key: `get` it with the same
     `select`. If that read is refused, the unit is gone or renamed: stop and
     tell the user.
   - A document guard (`add-key`, `append-key-item` on an absent key) or a
     collection guard (`insert-item`): `map` the file for the new `revision` or
     collection `revision`, and check that the key or item is still absent.
   - A file record: `query` the collection, or `map` the file, for the new
     record `revision`.
   - Named by position: the place may now hold another item, so do not read the
     same position and write there. If the error carries `relocated`, `get` that
     `select`. Otherwise find the item by its text with `find` or `query`, and
     check that it is the same item. If you cannot find it exactly once, stop
     and tell the user.
2. Compare the new text with what you read before. Another writer made the
   change.
3. If your change still applies, plan it again against the new text, so that
   the other writer's change stays. If it does not apply, tell the user.
4. Write with the new guard.

A batch that is refused changed nothing, so send all of its ops again with new
guards.

## Typed collections

`.rivet/project.json` can bind a schema to the checkbox list under a heading,
for example the `## Action` list of each file in `tracking/`. Each item is then a
record with fields such as `done`, `title` and a label like `Gate`. Use `query`
to find items, `update-item` to change fields and `insert-item` to add an item.
`update-item` changes only the fields that you name and keeps the rest of the
item. One request can fill an empty final label and add new labels.
`.rivet/project.json` and `.rivet/schemas/` show the fields.

## OKF bundles

An Open Knowledge Format (OKF) bundle is a directory of Markdown concepts with
YAML frontmatter. In a markrivet project, these rules apply in addition to the
rules above and to the OKF specification.

1. **Write the frontmatter one key at a time.** Never write the frontmatter
   block as a whole, and never parse it and write it back. That changes the
   bytes of values that you did not change. Use one key op for each change:
   - a scalar such as `status`, `stale_after` or `description`: `set` with
     `{"kind": "frontmatter_key", "key": "stale_after"}`;
   - a field of a mapping, such as `generated.at`: `set-key-field` with
     `"key_path": ["generated", "at"]`;
   - several fields of that mapping: `set-key-fields` with `"key": "generated"`
     and a `fields` list of field/value pairs;
   - a new `verified` entry: `append-key-item` with `"key": "verified"` and
     `"item": {"by": "human:<id>", "at": "<RFC 3339 time>"}`;
   - a scalar key that the concept does not have: `add-key`.

   markrivet cannot add a mapping such as `generated`, a field missing from
   one, or an entry to a `verified` key that holds a single mapping, a scalar
   or an empty value instead of a list. If a change needs one of these, tell the user and stop.
2. **Keep unknown keys.** Do not remove or change a key that you do not
   recognize, for example an `x-` extension key. The specification requires
   that a writer keep unknown keys (v0.3 section 4.1).
3. **Change `generated.at` only for a content change that you made.** A content
   change alters what the concept says: its body, `description`, `title`,
   `resource` or a fact. Then set `generated.at` to the current time in the
   form `2026-12-06T10:00:00Z` or `2026-12-06T23:00:00+13:00` (uppercase `T`
   and `Z`), and `generated.by` to your own actor,
   `<tool>/<model>`. Change both fields atomically with one `set-key-fields`
   write: `"key": "generated", "fields": [{"field": "at", "value": "<RFC 3339 time>"}, {"field": "by", "value": "<tool>/<model>"}]`.
   Use the parent key's `revision` from `get` as the guard. Tell the user that
   the concept needs a new verification.
4. **Do not change `generated` for any other edit.** Leave it alone for a change
   to `stale_after`, `status`, `tags` or `verified`, a link or a link fix, a
   typo or whitespace fix, or a stamp. Under v0.3 section 5.3, a `verified`
   entry counts only if it is not older than `generated.at`. If you move
   `generated.at` without a content change, a reviewed concept becomes
   unverified.
5. **Record a verification only when a person confirmed it.** Add a `verified`
   entry only for a person who confirmed the content and gave their id. Never
   add one for your own work.
6. **Use the record write when the project binds concepts.** If
   `.rivet/project.json` binds the concepts as file records (`"item": "file"`),
   one `update-item` changes several keys under the record guard from `query`
   or `map`. The record is named by `path`, with no `id` or `select`:
   `{"path": "metrics/revenue.md", "collection": "concepts", "guard": "<record revision>", "set": {"stale_after": "2027-03-31T00:00:00Z"}, "append": {"verified": {"by": "human:<id>", "at": "<RFC 3339 time>"}}}`.
   Rules 2 to 5 still apply.
7. **Change the body like any other file.** Use `replace-in-section`, `set` or
   `append` on a body section, never Edit. A `write` batch can hold the body
   change and the `set_key_fields` update of both `generated` fields together.
