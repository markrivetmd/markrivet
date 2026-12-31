# Working on Rivet

Rivet's job is to never lose or misplace a byte of someone's Markdown while
agents write to it concurrently. Changes are judged against that first.

## What is authoritative

1. The executable tests under `crates/*/tests` and `examples/tracker/walkthrough.sh`.
2. [docs/usage.md](docs/usage.md) (the user contract) and
   [docs/parser-contract.md](docs/parser-contract.md) (the implementation
   contract). Keep both true in the present tense as the code changes.
3. `research/`: historical design research, kept in the private working
   repository and not in the published tree. It motivates, it does not
   specify. Its proposed features, API sketches and token estimates are not
   commitments or results. Do not cite it as evidence that something works.

When code and docs disagree, one of them is a bug; fix it in the same change.

## Rules for changes

- **Fix a missed rule once.** Before patching a review finding that is a missed
  case, grep for the rule's other copies. With two or more copies, unify them
  first and fix the case once.
- **Write-safety claims need evidence in the same change.** A new or changed
  write path needs a test showing bytes outside its declared edit are
  preserved, a refused write leaves the file byte-identical, and stays keep
  their attachment. Anything touching locking, rereading or replacement needs
  a multi-process test in `crates/markrivet-cli/tests/concurrency.rs` using the
  debug-build pause and fault hooks (`RIVET_TEST_PAUSE`, `RIVET_TEST_FAULT`).
- **Unsupported input is refused explicitly.** Add a diagnostic and a test
  for the refusal rather than guessing a target, falling back to whole-file or
  whole-frontmatter serialisation, or coercing a value.
- **Every documented command runs.** Examples in `docs/usage.md` come from, or
  are checked by, the walkthrough script or a CLI test. Label anything not
  implemented as such.
- **markstay behaviour is checked against markstay.** Attachment, child
  ownership and digests are tested against vectors in
  `crates/markrivet-core/tests/fixtures/markstay/`. `generate.py` there regenerates
  the reference vectors from the markstay Python linter; regenerate only when
  the pinned spec changes, and update the pinned hash in the test with it.
- **Fixtures are synthetic.** No real tracker content, names or private paths
  in tests, examples or docs.
- **Measurements are labelled.** Keep hypotheses, estimates and observed
  results apart; a token or latency number names its tokenizer, model and
  harness, or it is marked as an estimate.
- **`benchmark/pilot/pilot.py` spends real money.** It calls a paid API on
  every run. Do not run it to check a change; the deterministic trials in
  `benchmark/trials/` cover that and cost nothing, and
  `benchmark/pilot/test_pilot.py` exercises the pilot's own budget and grading
  offline. A pilot run needs an explicit budget agreed beforehand, and its
  caps are passed on the command line, not edited out: the defaults are the
  approval, and the tool refuses a value above them.
- **A grader change needs a case in `test_pilot.py`.** These graders decide
  what gets published about rivet against its baselines, and the failures that
  matter are the ones where a condition looks correct: an edit silently lost,
  a five-edit workload credited for one, a read-only task that damaged the
  corpus. Add the case that would have caught it.
- **The agent skill follows the CLI.**
  `plugins/markrivet/skills/markrivet/SKILL.md` restates the commands, fields
  and refusals an agent relies on. A change to one of them updates the skill
  in the same change.

## Checks

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
# the macOS code, checked from Linux (rustup target add aarch64-apple-darwin)
CARGO_TARGET_DIR=target/mac \
  cargo clippy --workspace --all-targets --target aarch64-apple-darwin -- -D warnings
cargo test --workspace
# the library's public surface: lists only the names lib.rs re-exports for a host
rm -rf target/doc && cargo doc --no-deps -p markrivet-core &&
  grep -oE '<li><a href="[^"#]+"' target/doc/markrivet_core/all.html
# benchmark generator tests, in the venv from benchmark/README.md
.venv/bin/python benchmark/harness/test_generator.py
# pilot harness: budget arithmetic and graders, offline and free
RIVET=target/debug/markrivet python3 benchmark/pilot/test_pilot.py
```

The published tree is checked for private paths, account names and copied
third-party pages before every push.

The concurrency tests spawn real `markrivet` processes and rely on debug-build
hooks, so run them in the default (debug) test profile.

## Layout

`crates/markrivet-cli` is the binary and `crates/test-support` the fixture
helpers every crate's tests include. `crates/markrivet-core/src` is the engine;
`lib.rs` declares its modules and the crate's public names. The names it re-exports
without `#[doc(hidden)]` are the supported library surface; the modules are hidden,
and `pub` items in them serve the CLI and the tests. `examples/host` is a program
that uses only that surface, and its test runs it.

Source text:

- `contract.rs`: the shared request and refusal types (selectors, positions,
  error codes, diagnostics).
- `git_object.rs`: parsing of git object ids and commit objects, with no git call.
- `markers.rs`: markstay marker spans on top of the pinned `markstay` crate.
- `yaml.rs`: frontmatter recognition, its scalar and collection reads, and value
  rendering.
- `markdown.rs`: the comrak queries planning and verification ask of a page (code
  extents, code spans wrapped across a line, the rendered page, a rendered item
  parsed on its own), and the `inspect` spike with its text runs, whose tests are in
  `markdown/text_runs_tests.rs`.
- `document.rs`: the owned document model (comrak): sections, items, stay
  attachment, revisions, evidence digests.
- `document/definitions.rs`: top-level definition runs and consumed prefixes,
  retaining the original parser's list guards.
- `find.rs`: literal text search over one document's body.

Files and git:

- `platform.rs`: what differs between Linux and macOS, behind one signature each. It
  uses no other module.
- `fs.rs`: project confinement, the lock, durable replacement, the document walk,
  test hooks.
- `editor_lock.rs`: Emacs's `.#<name>` lock, parsed and checked for a live owner
  before a write publishes.
- `git.rs`: how every git child runs, the state a commit-mode write pins, and index
  and move fences.
- `git/locks.rs`: stale-lock clearing and the Linux and macOS process scans, with
  their veto tests.

Records and planning:

- `schema.rs`: project configuration, schemas, bindings, typed extraction and
  rendering, query.
- `citations.rs`: `item:` and `section:` citations, and the one choice of which unit
  carries a stay id across collections and their archives.
- `native.rs`: source identity rules shared by archive copies, moves, evidence
  refresh and `doctor`.
- `ready.rs`: readiness for `query`, from each open item's wait field, and the files
  outside a collection that `query` and `locate` both look ids up in.
- `conflict.rs`: who changed a guarded target, attached to a refusal without
  changing it.
- `edit.rs`: operation planning and whole-candidate verification.
- `edit/intent.rs`: what each operation may change, checked independently of its plan.
- `edit/move_intent.rs`: item and section placement, and what a move may change.
- `edit/record.rs`: file-record writes, from a request to its key edits.
- `edit/refresh.rs`: evidence refresh of named stays.
- `edit/stays.rs`: marker repair: dropping a stay that names nothing or duplicates
  another, and minting the one a list lacks.
- `edit/carrier.rs`: whether the text before a child stay lets it be read as a marker
  (markstay §3.4).

Operations:

- `transaction.rs`: the locked lifecycle that guarded writes, archive copies and
  moves share.
- `commit.rs`, `commit/pair.rs`: per-write commits, pending records, receipts and
  recovery, for one file and for a move's two.
- `relocate.rs`: item and section move planning, the two-path receipt, replay and
  recovery preconditions.
- `archive.rs`: archive copies and the provenance a later deletion needs.
- `delete_receipt.rs`: the portable receipt of one guarded deletion, and its replay.
- `history.rs`: an item's first-parent git history, and restore preparation.
- `prune_snapshot.rs`: the immutable inputs a prune policy reads.
- `status.rs`: each bound document's git state and commit bookkeeping; its unit tests
  are in `status/tests.rs`.
- `analytics.rs`, `analytics/bundle.rs`: read-only metrics, saved views and export
  bundles.

Entry points:

- `api.rs`: the JSON contract, dispatching every request.
- `doctor.rs`, `doctor/repository.rs`: collection and repository diagnosis.

The groups are listed lowest first: a module uses its own group and earlier ones.
Nothing enforces that, and these uses of a later group break it:

- `contract` holds `conflict`'s evidence in a diagnostic.
- `yaml` checks dates with `schema::valid_date`.
- `fs` uses `schema` (globs, configuration for `archive_mkdir`), `analytics` (name
  and path checks) and `delete_receipt::require_canonical`.
- `schema` holds the configuration types of `commit` and `prune_snapshot`.
- `edit` uses `archive`'s section units, markers and task positions (`boxes`), and
  `relocate::refused`.
- `archive`, `relocate` and `transaction` build `api` responses.

Within a group there is no order: `schema` and `edit` use each other, as do
`document` and `markdown`, `fs` and `editor_lock`, `commit` and `relocate`, and
`api` and `doctor`. With those and the exceptions, every module but
`git_object` is in one dependency cycle, so do not read the groups as separable
crates. A change that adds another use of a later group lists it here.
