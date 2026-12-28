//! File-scoped first-parent evidence and pure restore preparation.
//! Reads never create persistent state or settle pending records.
use crate::document::{Document, Target};
use crate::fs::{MAX_FILE_BYTES, Project};
use crate::git::{Git, GitError, ReadBudget, Repo};
use crate::git_object::{OidCase, parse_commit, valid_oid};
use crate::{Diagnostic, ErrorCode, Selector};
use serde::{Serialize, Serializer};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

const MIB: usize = 1024 * 1024;
const MAX_COMMITS: usize = 10_000;
// Raw headers still prove every first-parent link, including unchanged files.
const MAX_WALK_COMMITS: usize = 1_000_000;
const WALK_PAGE: usize = 128;
fn max_commits() -> usize {
    #[cfg(debug_assertions)]
    if let Some(limit) = std::env::var("RIVET_TEST_HISTORY_COMMITS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| *n > 0 && *n < MAX_COMMITS)
    {
        return limit;
    }
    MAX_COMMITS
}
fn max_walk_commits() -> usize {
    #[cfg(debug_assertions)]
    if let Some(limit) = std::env::var("RIVET_TEST_HISTORY_WALK_COMMITS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| *n > 0 && *n < MAX_WALK_COMMITS)
    {
        return limit;
    }
    MAX_WALK_COMMITS
}
const MAX_BLOBS: usize = 1_000;
const MAX_BYTES: usize = 64 * MIB;
/// Debug tests lower the shared history budget without a 64 MiB fixture.
fn max_bytes() -> usize {
    #[cfg(debug_assertions)]
    if let Some(limit) = std::env::var("RIVET_TEST_HISTORY_BYTES")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| *n > ENVELOPE_RESERVE && *n < MAX_BYTES)
    {
        return limit;
    }
    MAX_BYTES
}
const MAX_METADATA: usize = 256 * 1024;
/// Debug tests lower the per-commit object bound independently of the request budget.
fn max_metadata() -> usize {
    #[cfg(debug_assertions)]
    if let Some(limit) = std::env::var("RIVET_TEST_HISTORY_METADATA_BYTES")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| *n > 0 && *n < MAX_METADATA)
    {
        return limit;
    }
    MAX_METADATA
}

fn fast_reads() -> bool {
    #[cfg(debug_assertions)]
    if std::env::var_os("RIVET_TEST_HISTORY_LEGACY").is_some() {
        return false;
    }
    max_bytes() == MAX_BYTES && max_metadata() == MAX_METADATA
}
// Leave room for counters, diagnostics, punctuation, and the API's ok field.
const ENVELOPE_RESERVE: usize = 16 * 1024;

#[derive(Clone, Debug, Serialize, PartialEq)]
struct State {
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    ids: Vec<String>,
    location: Option<Value>,
    // Structural history alone does not certify current-schema restoration.
    replayable: bool,
}

impl State {
    fn empty(status: &'static str, reason: Option<&'static str>) -> Self {
        Self {
            status,
            reason,
            content: None,
            revision: None,
            kind: None,
            ids: vec![],
            location: None,
            replayable: false,
        }
    }
}

fn shared<S: Serializer>(state: &Arc<State>, serializer: S) -> Result<S::Ok, S::Error> {
    state.as_ref().serialize(serializer)
}

#[derive(Clone, Debug, Serialize, PartialEq)]
struct Snapshot {
    blob: Option<String>,
    mode: Option<String>,
    #[serde(serialize_with = "shared")]
    state: Arc<State>,
}

impl Snapshot {
    fn absent() -> Self {
        Self {
            blob: None,
            mode: None,
            state: Arc::new(State::empty("absent", None)),
        }
    }
    fn gap(reason: &'static str) -> Self {
        Self {
            blob: None,
            mode: None,
            state: Arc::new(State::empty("gap", Some(reason))),
        }
    }
}

#[derive(Serialize)]
struct Transition {
    commit: String,
    first_parent: Option<String>,
    before_rev: Option<String>,
    after_rev: Option<String>,
    event: &'static str,
    integration: bool,
    author: String,
    committer: String,
    message: String,
    // Git metadata is forgeable. No receipt or creator Session is inferred.
    writer_session: Option<String>,
    before: Snapshot,
    after: Snapshot,
}

#[derive(Default, Serialize)]
struct Coverage {
    complete: bool,
    root_reached: bool,
    shallow: bool,
    commits_scanned: usize,
    distinct_blobs: usize,
    decoded_bytes: usize,
    git_received_bytes: usize,
    retained_detail_bytes: usize,
    compact_response_bytes: usize,
    pretty_response_bytes: usize,
    boundary: Option<String>,
    diagnostics: Vec<Value>,
}

enum Failure {
    Limit(&'static str),
    Gap(&'static str),
}

struct Reader {
    git: Git,
    budget: Arc<ReadBudget>,
    retryable_failure: Arc<AtomicBool>,
    oid_len: usize,
    cache: BTreeMap<String, Arc<State>>,
    commits: RefCell<BTreeMap<String, Vec<u8>>>,
    order: Vec<String>,
    path: String,
    next_page: Option<String>,
    // Inclusive raw and file-changing depths from the seed, retained across pages.
    depths: BTreeMap<String, (usize, usize)>,
    changed: BTreeSet<String>,
    file_offset: usize,
    conservative: bool,
    raw_fallback: bool,
    restoring: bool,
    aliases: BTreeMap<String, String>,
    snapshots: BTreeMap<String, Snapshot>,
    coverage: Coverage,
}

impl Reader {
    fn walk_limit(&self) -> usize {
        if self.conservative {
            max_commits()
        } else {
            max_walk_commits()
        }
    }

    fn walk_failure(&self) -> Diagnostic {
        failure(Failure::Limit(if self.conservative {
            "commits"
        } else {
            "walk_commits"
        }))
    }

    fn command(&self, args: &[&str], cap: usize) -> Result<Vec<u8>, Failure> {
        self.inspect(args, None, cap)
    }

    fn inspect(&self, args: &[&str], input: Option<&[u8]>, cap: usize) -> Result<Vec<u8>, Failure> {
        let result = self
            .git
            .inspect_input_limit(args, input, cap)
            .map_err(|e| match e {
                GitError::OutputLimit(b) => Failure::Limit(b),
                GitError::Deadline => Failure::Gap("git_deadline"),
                _ => Failure::Gap("git_unavailable"),
            })
            .and_then(|out| {
                if out.ok() {
                    Ok(out.stdout)
                } else {
                    Err(Failure::Gap("missing_object"))
                }
            });
        if result.is_err() {
            self.retryable_failure.store(true, Ordering::Relaxed);
        }
        result
    }

    fn object(&self, kind: &str, oid: &str, cap: usize) -> Result<Vec<u8>, Failure> {
        if !valid_oid(oid, self.oid_len, OidCase::Canonical) {
            return Err(Failure::Gap("invalid_object_id"));
        }
        if kind == "commit" {
            self.check_commit(oid)?;
            if let Some(bytes) = self.commits.borrow().get(oid) {
                return Ok(bytes.clone());
            }
            self.prefetch(oid)?;
            if let Some(bytes) = self.commits.borrow().get(oid) {
                return Ok(bytes.clone());
            }
        }
        let size = self.command(&["cat-file", "-s", oid], 64)?;
        let size = std::str::from_utf8(&size)
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .ok_or(Failure::Gap("invalid_object_size"))?;
        if size > cap {
            return Err(Failure::Limit(if kind == "blob" {
                "blob_bytes"
            } else {
                "metadata_bytes"
            }));
        }
        let bytes = self.command(&["cat-file", kind, oid], cap)?;
        if bytes.len() != size {
            return Err(Failure::Gap("object_size_changed"));
        }
        Ok(bytes)
    }

    fn snapshot(&mut self, rev: &str, path: &str, id: &str) -> Result<Snapshot, Failure> {
        let representative = self.aliases.get(rev).map_or(rev, String::as_str).to_owned();
        if let Some(snapshot) = self.snapshots.get(&representative) {
            return Ok(snapshot.clone());
        }
        let snapshot = self.read_snapshot(&representative, path, id)?;
        self.snapshots.insert(representative, snapshot.clone());
        Ok(snapshot)
    }

    fn read_snapshot(&mut self, rev: &str, path: &str, id: &str) -> Result<Snapshot, Failure> {
        let tree = self.command(&["ls-tree", "-z", rev, "--", path], MIB)?;
        if tree.is_empty() {
            return Ok(Snapshot::absent());
        }
        let mut entries = tree.split(|b| *b == 0).filter(|s| !s.is_empty());
        let entry = entries.next().ok_or(Failure::Gap("invalid_tree_entry"))?;
        if entries.next().is_some() {
            return Err(Failure::Gap("ambiguous_tree_entry"));
        }
        let split = entry
            .iter()
            .position(|b| *b == b'\t')
            .ok_or(Failure::Gap("invalid_tree_entry"))?;
        if &entry[split + 1..] != path.as_bytes() {
            return Err(Failure::Gap("invalid_tree_path"));
        }
        let meta =
            std::str::from_utf8(&entry[..split]).map_err(|_| Failure::Gap("invalid_tree_entry"))?;
        let fields: Vec<_> = meta.split(' ').collect();
        let [mode, kind, oid] = fields.as_slice() else {
            return Err(Failure::Gap("invalid_tree_entry"));
        };
        if !valid_oid(oid, self.oid_len, OidCase::Canonical) {
            return Err(Failure::Gap("invalid_object_id"));
        }
        if !matches!(*mode, "100644" | "100755") || *kind != "blob" {
            return Ok(Snapshot {
                blob: Some((*oid).into()),
                mode: Some((*mode).into()),
                state: Arc::new(State::empty("gap", Some("unsupported_snapshot_mode"))),
            });
        }
        let state = if let Some(state) = self.cache.get(*oid) {
            state.clone()
        } else {
            if self.cache.len() >= MAX_BLOBS {
                return Err(Failure::Limit("distinct_blobs"));
            }
            let remaining = max_bytes().saturating_sub(self.coverage.decoded_bytes);
            // Probe size before receiving a blob, including the cumulative cap.
            let bytes = match self.object("blob", oid, (MAX_FILE_BYTES as usize).min(remaining)) {
                Err(Failure::Limit("blob_bytes")) if remaining < MAX_FILE_BYTES as usize => {
                    return Err(Failure::Limit("decoded_bytes"));
                }
                result => result?,
            };
            self.coverage.decoded_bytes += bytes.len();
            let state = match std::str::from_utf8(&bytes) {
                Ok(source) => extract(source, id),
                Err(_) => State::empty("gap", Some("invalid_utf8")),
            };
            let state = Arc::new(state);
            self.cache.insert((*oid).into(), state.clone());
            self.coverage.distinct_blobs = self.cache.len();
            state
        };
        Ok(Snapshot {
            blob: Some((*oid).into()),
            mode: Some((*mode).into()),
            state,
        })
    }

    fn observe(&mut self, rev: &str, path: &str, id: &str) -> Result<Snapshot, Failure> {
        match self.snapshot(rev, path, id) {
            Ok(s) => Ok(s),
            Err(Failure::Gap(reason)) => Ok(Snapshot::gap(reason)),
            Err(e) => Err(e),
        }
    }
}

impl Reader {
    fn fall_back_to_headers(&mut self) {
        // A fallback's read footprint depends on mutable shallow/object
        // availability too, so it cannot supply a reusable refusal budget.
        self.retryable_failure.store(true, Ordering::Relaxed);
        self.conservative = true;
        self.raw_fallback = true;
        self.next_page = None;
    }

    fn check_commit(&self, oid: &str) -> Result<(), Failure> {
        if let Some(&(raw, changes)) = self.depths.get(oid) {
            // Earlier proven pages can have fewer changes than raw commits.
            // After a path failure, the entire raw depth still limits traversal.
            if (self.conservative && raw > max_commits())
                || self.file_offset + changes > max_commits()
            {
                return Err(Failure::Limit("commits"));
            }
            if raw > max_walk_commits() {
                return Err(Failure::Limit("walk_commits"));
            }
        }
        Ok(())
    }

    /// Fetch only the next raw interval. The excluded sentinel bounds the path
    /// query too: old damage and large old tails cannot affect a recent proof.
    fn page(&mut self, tip: &str) -> Result<(), Failure> {
        let start = self.order.len();
        let count = WALK_PAGE.min(max_walk_commits().saturating_sub(start)) + 1;
        let count_arg = format!("--max-count={count}");
        let walk = self.command(
            &["rev-list", "--first-parent", &count_arg, tip],
            count * (self.oid_len + 1),
        );
        let bytes = match walk {
            Ok(bytes) => bytes,
            Err(Failure::Gap(reason)) => {
                if self.restoring && reason != "missing_object" {
                    return Err(Failure::Gap(reason));
                }
                // Reads retain completed pages and at most this page's tip.
                // Restore can follow available raw headers past missing objects.
                // Do not retry or reset the shared received-byte allowance.
                note(&mut self.coverage, reason);
                self.fall_back_to_headers();
                self.append_raw(tip);
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let walk = std::str::from_utf8(&bytes).map_err(|_| Failure::Gap("invalid_history_walk"))?;
        let mut page: Vec<String> = walk.lines().map(str::to_owned).collect();
        if page.first().map(String::as_str) != Some(tip)
            || page.len() > count
            || page.iter().any(|oid| {
                !valid_oid(oid, self.oid_len, OidCase::Canonical) || self.depths.contains_key(oid)
            })
            || page.iter().collect::<BTreeSet<_>>().len() != page.len()
        {
            return Err(Failure::Gap("invalid_history_walk"));
        }
        self.next_page = (page.len() == count).then(|| page.pop().expect("sentinel"));
        if page.is_empty() {
            // Raw quota's sentinel is still available as a preimage, never a commit.
            self.append_raw(tip);
            return Ok(());
        }
        let mut args = vec!["rev-list", "--first-parent", "--full-history", tip];
        let exclude = self.next_page.as_ref().map(|oid| format!("^{oid}"));
        if let Some(exclude) = &exclude {
            args.push(exclude);
        }
        args.extend(["--", &self.path]);
        let changes = if self.conservative {
            None
        } else {
            match self.command(&args, WALK_PAGE * (self.oid_len + 1)) {
                Ok(bytes) => Some(bytes),
                Err(Failure::Gap(_)) => {
                    self.conservative = true;
                    None
                }
                Err(e) => return Err(e),
            }
        };
        let mut changed = BTreeSet::new();
        if let Some(bytes) = changes {
            let changes =
                std::str::from_utf8(&bytes).map_err(|_| Failure::Gap("invalid_history_walk"))?;
            for oid in changes.lines() {
                if !page.iter().any(|rev| rev == oid) || !changed.insert(oid.to_owned()) {
                    return Err(Failure::Gap("invalid_history_walk"));
                }
            }
        }
        let mut file_depth = self
            .order
            .last()
            .and_then(|oid| self.depths.get(oid))
            .map_or(0, |d| d.1);
        let mut representative = tip.to_owned();
        for (i, oid) in page.iter().enumerate() {
            let changes_file = self.conservative || changed.contains(oid);
            file_depth += usize::from(changes_file);
            self.depths.insert(oid.clone(), (start + i + 1, file_depth));
            if changes_file {
                self.changed.insert(oid.clone());
            }
            if !self.conservative && fast_reads() {
                self.aliases.insert(oid.clone(), representative.clone());
                if changed.contains(oid) {
                    representative = page
                        .get(i + 1)
                        .or(self.next_page.as_ref())
                        .cloned()
                        .unwrap_or_default();
                }
            }
        }
        // The sentinel's snapshot is needed to describe the page's last commit.
        if !self.conservative
            && fast_reads()
            && let Some(next) = &self.next_page
        {
            self.aliases.insert(next.clone(), representative);
        }
        self.order.extend(page);
        Ok(())
    }

    fn append_raw(&mut self, oid: &str) {
        let file_depth = self
            .order
            .last()
            .and_then(|oid| self.depths.get(oid))
            .map_or(0, |d| d.1);
        self.depths
            .insert(oid.into(), (self.order.len() + 1, file_depth + 1));
        self.changed.insert(oid.into());
        self.order.push(oid.into());
    }

    fn visit(&mut self, oid: &str) -> Result<(), Failure> {
        if !self.depths.contains_key(oid) {
            if self.raw_fallback {
                self.append_raw(oid);
            } else if self.next_page.as_deref() == Some(oid) {
                self.page(oid)?;
            } else {
                return Err(Failure::Gap("invalid_history_walk"));
            }
        }
        self.check_commit(oid)
    }

    fn seed(&mut self, tip: &str, path: &str, restoring: bool) -> Result<(), Failure> {
        self.order.clear();
        self.aliases.clear();
        self.depths.clear();
        self.changed.clear();
        self.path = path.into();
        self.next_page = None;
        self.file_offset = 0;
        self.conservative = false;
        self.raw_fallback = false;
        self.restoring = restoring;
        self.page(tip)
    }

    fn seed_restore(&mut self, tip: &str, path: &str) -> Result<(), Diagnostic> {
        self.seed(tip, path, true).map_err(failure)
    }

    /// Batch only bounded commit objects, probing sizes before receiving bodies.
    /// Metadata is still parsed in traversal order, including unchanged commits.
    fn prefetch(&self, oid: &str) -> Result<(), Failure> {
        if !fast_reads() {
            return Ok(());
        }
        let Some(start) = self.depths.get(oid).map(|depth| depth.0 - 1) else {
            return Ok(());
        };
        let wanted = &self.order[start..(start + 64).min(self.order.len())];
        let input = wanted
            .iter()
            .map(|oid| format!("{oid}\n"))
            .collect::<String>();
        let info = self.inspect(
            &["cat-file", "--batch-check"],
            Some(input.as_bytes()),
            16 * 1024,
        )?;
        let info = std::str::from_utf8(&info).map_err(|_| Failure::Gap("invalid_object_size"))?;
        let mut count = 0;
        let mut cap = 0;
        for (line, expected) in info.lines().zip(wanted) {
            let fields: Vec<_> = line.split(' ').collect();
            let [actual, "commit", size] = fields.as_slice() else {
                break;
            };
            let Some(size) = size.parse::<usize>().ok() else {
                break;
            };
            if *actual != expected || size > max_metadata() {
                break;
            }
            cap += size + line.len() + 2;
            count += 1;
        }
        // Leave space for future snapshots; use ordinary incremental reads near
        // the aggregate ceiling rather than failing on speculative metadata.
        if count == 0
            || cap > max_bytes().saturating_sub(self.budget.received.load(Ordering::Relaxed)) / 4
        {
            return Ok(());
        }
        let input = wanted[..count]
            .iter()
            .map(|oid| format!("{oid}\n"))
            .collect::<String>();
        let bytes = self.inspect(&["cat-file", "--batch"], Some(input.as_bytes()), cap)?;
        let mut tail = bytes.as_slice();
        let mut cache = self.commits.borrow_mut();
        for expected in &wanted[..count] {
            let end = tail
                .iter()
                .position(|b| *b == b'\n')
                .ok_or(Failure::Gap("invalid_object_size"))?;
            let header = std::str::from_utf8(&tail[..end])
                .map_err(|_| Failure::Gap("invalid_object_size"))?;
            let fields: Vec<_> = header.split(' ').collect();
            let [actual, "commit", size] = fields.as_slice() else {
                return Err(Failure::Gap("invalid_object_size"));
            };
            let size = size
                .parse::<usize>()
                .map_err(|_| Failure::Gap("invalid_object_size"))?;
            tail = &tail[end + 1..];
            if *actual != expected
                || size > max_metadata()
                || tail.len() <= size
                || tail[size] != b'\n'
            {
                return Err(Failure::Gap("object_size_changed"));
            }
            cache.insert(expected.clone(), tail[..size].to_vec());
            tail = &tail[size + 1..];
        }
        if !tail.is_empty() {
            return Err(Failure::Gap("object_size_changed"));
        }
        Ok(())
    }
}

fn extract(source: &str, id: &str) -> State {
    let doc = match Document::parse(source) {
        Ok(doc) => doc,
        Err(_) => return State::empty("gap", Some("unsupported_parser_input")),
    };
    if doc.write_blocker.is_some() {
        return State::empty("gap", Some("unsupported_parser_input"));
    }
    if !doc.ids.contains_key(id) && !doc.conflicted.iter().any(|i| i == id) {
        // Malformed carriers could have hidden the requested identity.
        if doc
            .diagnostics
            .iter()
            .any(|d| d.code == ErrorCode::MalformedMarker)
        {
            return State::empty("gap", Some("unsupported_parser_input"));
        }
        return State::empty("absent", None);
    }
    let target = match doc.resolve(&Selector::Id { id: id.into() }) {
        Ok(target) => target,
        Err(e) => {
            return State::empty(
                "gap",
                Some(if e.code == ErrorCode::DuplicateId {
                    "history_identity_ambiguous"
                } else {
                    "unaddressed_identity"
                }),
            );
        }
    };
    let mut ids = doc.target_ids(target);
    ids.sort();
    let mut state = State::empty("present", None);
    state.ids = ids;
    state.revision = Some(doc.target_revision(target));
    match target {
        Target::Item { list, item } => {
            state.kind = Some("item".into());
            state.content = Some(doc.item_content(list, item));
            state.location = Some(location(&doc, list));
        }
        Target::Section(_) => state.kind = Some("section".into()),
        Target::Block(b) => state.kind = Some(doc.blocks[b].kind.into()),
        _ => state.kind = Some("other".into()),
    }
    state
}

fn location(doc: &Document, list: usize) -> Value {
    let block = doc.lists[list].block;
    let owner = doc.section_of(doc.blocks[block].span.start);
    let mut chain = vec![];
    let mut section = owner;
    let mut supported = true;
    while let Some(s) = section {
        let mut ids = doc.section_ids(s);
        ids.sort();
        supported &= !ids.is_empty()
            && ids.iter().all(|id| {
                doc.resolve(&Selector::Id { id: id.clone() }).ok() == Some(Target::Section(s))
            });
        chain.push(ids);
        section = doc.sections[s].parent;
    }
    chain.reverse();
    let mut list_ids = doc.target_ids(Target::Block(block));
    list_ids.sort();
    let list_supported = !list_ids.is_empty()
        && list_ids.iter().all(|id| {
            doc.resolve(&Selector::Id { id: id.clone() }).ok() == Some(Target::Block(block))
        });
    let direct_lists = doc
        .lists
        .iter()
        .filter(|l| doc.section_of(doc.blocks[l.block].span.start) == owner)
        .count();
    let parent = if list_supported {
        json!({"ids": list_ids})
    } else if list_ids.is_empty() && direct_lists == 1 {
        json!({"sole_direct_list": true})
    } else {
        supported = false;
        Value::Null
    };
    json!({"supported": supported, "sections": chain, "parent_list": parent})
}

fn failure(error: Failure) -> Diagnostic {
    match error {
        Failure::Limit(reason) => Diagnostic::new(ErrorCode::HistoryResourceLimit, reason),
        Failure::Gap(reason) => Diagnostic::new(ErrorCode::HistoryGap, reason),
    }
}

fn reader(project: &Project, budget: Arc<ReadBudget>) -> Result<(Reader, Repo), Diagnostic> {
    let git = Git::new(project).bounded(budget.clone());
    let repo = Repo::inspect_with(git.clone(), project);
    if let Some(boundary) = *budget.exceeded.lock().expect("budget mutex") {
        return Err(Diagnostic::new(ErrorCode::HistoryResourceLimit, boundary));
    }
    if let Some(reason) = repo.error.as_ref().or(repo.layout.as_ref()) {
        return Err(Diagnostic::new(
            ErrorCode::HistoryUnavailable,
            reason.clone(),
        ));
    }
    if repo.too_old || repo.head.is_none() || repo.branch.is_none() {
        return Err(Diagnostic::new(
            ErrorCode::HistoryUnavailable,
            "restoration needs a supported repository with committed HEAD on a branch",
        ));
    }
    let len = repo.head.as_ref().expect("HEAD").len();
    if !matches!(len, 40 | 64) {
        return Err(Diagnostic::new(
            ErrorCode::HistoryUnavailable,
            "unsupported object format",
        ));
    }
    Ok((
        Reader {
            git,
            budget: budget.clone(),
            retryable_failure: Arc::new(AtomicBool::new(false)),
            oid_len: len,
            cache: BTreeMap::new(),
            commits: RefCell::new(BTreeMap::new()),
            order: vec![],
            path: String::new(),
            next_page: None,
            depths: BTreeMap::new(),
            changed: BTreeSet::new(),
            file_offset: 0,
            conservative: false,
            raw_fallback: false,
            restoring: false,
            aliases: BTreeMap::new(),
            snapshots: BTreeMap::new(),
            coverage: Coverage::default(),
        },
        repo,
    ))
}

fn present(state: &State) -> Result<(), Diagnostic> {
    let error = match state.status {
        "absent" => Some(ErrorCode::HistoryTargetAbsent),
        "gap" => Some(if state.reason == Some("history_identity_ambiguous") {
            ErrorCode::HistoryIdentityAmbiguous
        } else {
            ErrorCode::HistoryGap
        }),
        _ if state.kind.as_deref() != Some("item") => Some(ErrorCode::HistoryKindChanged),
        _ if state
            .location
            .as_ref()
            .is_none_or(|l| l["supported"] != true) =>
        {
            Some(ErrorCode::HistoryLocationUnsupported)
        }
        _ => None,
    };
    match error {
        Some(code) => Err(Diagnostic::new(
            code,
            state
                .reason
                .unwrap_or("snapshot is not a supported live item"),
        )),
        None => Ok(()),
    }
}

fn same_identity(state: &State, current: &State) -> Result<(), Diagnostic> {
    present(state)?;
    if state.ids != current.ids {
        return Err(Diagnostic::new(
            ErrorCode::HistoryLineageBoundary,
            "the item's own ID set changed",
        ));
    }
    if state.location != current.location {
        return Err(Diagnostic::new(
            ErrorCode::HistoryLocationChanged,
            "the item's stable location changed",
        ));
    }
    Ok(())
}

fn editable(state: &State) -> Option<&str> {
    // Use the same trailing-block normalization as set_item's renderer.
    state
        .content
        .as_deref()
        .map(|s| s.trim_end_matches([' ', '\t', '\r', '\n']))
}

fn current_bound(
    project: &Project,
    path: &str,
    collection: &str,
    doc: &Document,
    id: &str,
) -> Result<(crate::schema::Bound, State), Diagnostic> {
    let bound = crate::schema::bind(project, collection)?;
    bound.refuse_file()?;
    if !bound.config.selects(path) {
        return Err(Diagnostic::new(
            ErrorCode::InvalidRequest,
            "path is outside this collection",
        ));
    }
    let state = extract(&doc.source, id);
    present(&state)?;
    let Target::Item { list, item } = doc.resolve(&Selector::Id { id: id.into() })? else {
        unreachable!("present item")
    };
    let inst = crate::schema::instance(doc, &bound)?;
    if !inst.is_some_and(|i| i.items.contains(&(list, item))) {
        return Err(Diagnostic::new(
            ErrorCode::InvalidItem,
            "item is outside the current collection",
        ));
    }
    Ok((bound, state))
}

fn restore_guard(
    path: &str,
    id: &str,
    state: &State,
    bound: &crate::schema::Bound,
    tip: &str,
    branch: &str,
) -> String {
    let identity = serde_json::to_vec(&(&state.ids, &state.location)).expect("identity");
    crate::revision(
        "item_restore",
        id,
        state.revision.as_ref().expect("revision").as_bytes(),
        &[
            path.as_bytes(),
            &identity,
            bound.name.as_bytes(),
            bound.binding.as_bytes(),
            bound.digest.as_bytes(),
            tip.as_bytes(),
            branch.as_bytes(),
        ],
    )
}

/// Verified immutable history carried from unlocked selection to landing preflight.
pub(crate) struct Assertion {
    path: String,
    id: String,
    branch: String,
    baseline: State,
    tip: String,
    // This inclusive tip-to-HEAD interval already agrees with baseline.
    // Reuse it only when the new chain reaches this HEAD; a rewind or rewrite
    // instead validates the full chain to the original supplied tip.
    verified: String,
    distance: usize,
    file_distance: usize,
    // Tip-to-source file charge, excluding the shared tip.
    source_files: usize,
    budget: Arc<ReadBudget>,
}

impl Assertion {
    fn check_file_distance(&self, distance: usize) -> Result<(), Diagnostic> {
        if distance + self.source_files > max_commits() {
            return Err(failure(Failure::Limit("commits")));
        }
        Ok(())
    }

    /// Validate against the exact HEAD/branch which landing will put in its Record.
    pub(crate) fn check(
        &self,
        project: &Project,
        head: Option<&str>,
        branch: Option<&str>,
    ) -> Result<(), Diagnostic> {
        if branch != Some(self.branch.as_str()) {
            return Err(Diagnostic::new(
                ErrorCode::HistoryChanged,
                "the observed branch changed",
            ));
        }
        let (mut reader, _) = reader(project, self.budget.clone())?;
        self.check_with(&mut reader, head).map(|_| ())
    }

    fn check_with(
        &self,
        reader: &mut Reader,
        head: Option<&str>,
    ) -> Result<(usize, usize), Diagnostic> {
        let head =
            head.ok_or_else(|| Diagnostic::new(ErrorCode::HistoryChanged, "HEAD disappeared"))?;
        if head == self.verified {
            self.check_file_distance(self.file_distance)?;
            return Ok((self.distance, self.file_distance));
        }
        reader.seed_restore(head, &self.path)?;
        let chain = reader.chain_to_any(head, &[&self.verified, &self.tip])?;
        let last = chain.last().expect("inclusive chain");
        let reuse = last == &self.verified;
        let distance = chain.len() + if reuse { self.distance - 1 } else { 0 };
        let file_distance = reader.depths[last].1
            + if reuse {
                self.file_distance
                    .saturating_sub(usize::from(reader.changed.contains(last)))
            } else {
                0
            };
        if distance > reader.walk_limit() {
            return Err(reader.walk_failure());
        }
        self.check_file_distance(file_distance)?;
        for oid in chain {
            let state = reader
                .snapshot(&oid, &self.path, &self.id)
                .map_err(failure)?
                .state;
            same_identity(&state, &self.baseline)?;
            if editable(&state) != editable(&self.baseline) {
                return Err(Diagnostic::new(
                    ErrorCode::HistoryChanged,
                    "the target changed after the supplied history tip",
                ));
            }
        }
        Ok((distance, file_distance))
    }
}

impl Reader {
    fn chain(&mut self, from: &str, until: &str) -> Result<Vec<String>, Diagnostic> {
        self.chain_to_any(from, &[until])
    }

    fn chain_to_any(&mut self, from: &str, until: &[&str]) -> Result<Vec<String>, Diagnostic> {
        let mut rev = Some(from.to_owned());
        let mut chain = vec![];
        for _ in 0..self.walk_limit() {
            let oid = rev.take().ok_or_else(|| {
                Diagnostic::new(
                    ErrorCode::HistoryRevisionUnreachable,
                    "supplied OID is not on the selected first-parent chain",
                )
            })?;
            self.visit(&oid).map_err(failure)?;
            let done = until.contains(&oid.as_str());
            if !done {
                rev = self.parent(&oid).map_err(failure)?;
            }
            chain.push(oid);
            if done {
                return Ok(chain);
            }
        }
        Err(self.walk_failure())
    }

    fn parent(&mut self, oid: &str) -> Result<Option<String>, Failure> {
        let bytes = self.object("commit", oid, max_metadata())?;
        let commit = parse_commit(&bytes, self.oid_len).map_err(Failure::Gap)?;
        let parent = commit.parents.first().map(|p| (*p).to_owned());
        if !self.raw_fallback {
            let index = self.depths[oid].0 - 1;
            let expected = self.order.get(index + 1).or(self.next_page.as_ref());
            if expected.is_some() && parent.as_ref() != expected {
                return Err(Failure::Gap("invalid_history_walk"));
            }
            if expected.is_none() && parent.is_some() {
                // A shallow walk can hide parents whose raw objects remain
                // readable. Preserve their bounded restore proof without
                // assuming the unproven file interval is unchanged.
                if self.command(&["rev-parse", "--is-shallow-repository"], 64)? != b"true\n" {
                    return Err(Failure::Gap("invalid_history_walk"));
                }
                self.fall_back_to_headers();
            }
        }
        Ok(parent)
    }
}

/// Refuse pending ownership uncertainty without recovering or creating bookkeeping.
pub(crate) fn no_pending(project: &Project, path: &str, operation: &str) -> Result<(), Diagnostic> {
    let records = crate::commit::pending_for_ownership(project)?;
    if records.iter().any(|r| r.paths().any(|p| p == path)) {
        let next = if operation == "guarded adopt" {
            "run markrivet commit-pending, then check again"
        } else {
            "run markrivet commit-pending separately"
        };
        return Err(Diagnostic::new(
            ErrorCode::PendingUnresolved,
            format!("{operation} does not settle pending records; {next}"),
        )
        .with_path(path));
    }
    Ok(())
}

/// Output consumed by the common locked writer, rather than another public write.
pub(crate) struct Prepared {
    pub op: crate::edit::Op,
    pub assertion: Assertion,
    pub response: Value,
    pub equal: bool,
}

impl Prepared {
    /// Selection used immutable Git objects before locking. Recheck the live
    /// item, binding and ancestry against the locked read before using that op.
    pub(crate) fn revalidate(
        &self,
        project: &Project,
        path: &str,
        doc: &Document,
        request: &Restore<'_>,
    ) -> Result<(), Diagnostic> {
        if crate::commit::per_write(crate::schema::load_config(project)?.git.as_ref()).is_none() {
            return Err(Diagnostic::new(
                ErrorCode::CommitRefused,
                "revert-item requires per-write commit mode",
            ));
        }
        no_pending(project, path, "restore")?;
        let (bound, current) = current_bound(project, path, request.collection, doc, request.id)?;
        let (mut reader, repo) = reader(project, self.assertion.budget.clone())?;
        let branch = repo.branch.as_deref().expect("branch");
        if restore_guard(
            path,
            request.id,
            &current,
            &bound,
            request.history_tip,
            branch,
        ) != request.guard
        {
            return Err(Diagnostic::new(
                ErrorCode::GuardConflict,
                "item_restore guard changed or has the wrong revision kind",
            ));
        }
        if branch != self.assertion.branch {
            return Err(Diagnostic::new(
                ErrorCode::HistoryChanged,
                "the observed branch changed",
            ));
        }
        self.assertion
            .check_with(&mut reader, repo.head.as_deref())?;
        Ok(())
    }
}

pub(crate) struct Restore<'a> {
    pub collection: &'a str,
    pub id: &'a str,
    pub history_tip: &'a str,
    pub guard: &'a str,
    pub rev: Option<&'a str>,
    budget: Arc<ReadBudget>,
}

impl<'a> Restore<'a> {
    pub(crate) fn new(
        collection: &'a str,
        id: &'a str,
        history_tip: &'a str,
        guard: &'a str,
        rev: Option<&'a str>,
    ) -> Self {
        Self {
            collection,
            id,
            history_tip,
            guard,
            rev,
            // Advisory preparation, its locked retry, and landing all spend
            // the same request allowance.
            budget: ReadBudget::new(max_bytes()),
        }
    }
}

/// An advisory refusal can carry the live inputs its immutable proof used.
pub(crate) struct PreparationRefusal {
    pub diagnostic: Diagnostic,
    inputs: Option<RefusalInputs>,
    proof_bytes: usize,
}

struct RefusalInputs {
    config: Value,
    revision: String,
    branch: String,
    head: String,
    retryable_failure: Arc<AtomicBool>,
    history_start: usize,
}

impl From<Diagnostic> for PreparationRefusal {
    fn from(diagnostic: Diagnostic) -> Self {
        Self {
            diagnostic,
            inputs: None,
            proof_bytes: 0,
        }
    }
}

impl PreparationRefusal {
    /// Run the ordinary locked preconditions once, then reuse only before the
    /// first history read. Changed or unreadable inputs retain the full retry.
    pub(crate) fn retry(
        self,
        project: &Project,
        path: &str,
        doc: &Document,
        request: &Restore<'_>,
    ) -> Result<Prepared, Diagnostic> {
        prepare_inner(project, path, doc, request, &mut None, Some(&self))
    }
}

pub(crate) fn prepare(
    project: &Project,
    path: &str,
    doc: &Document,
    request: &Restore,
) -> Result<Prepared, PreparationRefusal> {
    let mut inputs = None;
    let result = prepare_inner(project, path, doc, request, &mut inputs, None);
    result.map_err(|diagnostic| {
        // Missing objects can become available without a ref move. Resource
        // cutoffs retain today's retry on the shared (possibly spent) budget.
        // Gaps, runner failures, deadlines and live planner/schema errors also
        // retry; only these proven history facts can bypass a second walk.
        let immutable = matches!(
            diagnostic.code,
            ErrorCode::HistoryRevisionUnreachable
                | ErrorCode::HistoryNoPreviousVersion
                | ErrorCode::HistoryLineageBoundary
                | ErrorCode::HistoryLocationChanged
                | ErrorCode::HistoryKindChanged
                | ErrorCode::HistoryLocationUnsupported
                | ErrorCode::HistoryTargetAbsent
                | ErrorCode::HistoryIdentityAmbiguous
        ) && inputs
            .as_ref()
            .is_some_and(|i| !i.retryable_failure.load(Ordering::Relaxed));
        let received = request.budget.received.load(Ordering::Relaxed);
        let proof_bytes = inputs.as_ref().map_or(0, |i| received - i.history_start);
        PreparationRefusal {
            diagnostic,
            inputs: if immutable { inputs } else { None },
            proof_bytes,
        }
    })
}

fn prepare_inner(
    project: &Project,
    path: &str,
    doc: &Document,
    request: &Restore,
    inputs: &mut Option<RefusalInputs>,
    prior: Option<&PreparationRefusal>,
) -> Result<Prepared, Diagnostic> {
    use crate::schema;
    let config = schema::load_config(project)?;
    if crate::commit::per_write(config.git.as_ref()).is_none() {
        return Err(Diagnostic::new(
            ErrorCode::CommitRefused,
            "revert-item requires per-write commit mode",
        ));
    }
    no_pending(project, path, "restore")?;
    let (bound, current) = current_bound(project, path, request.collection, doc, request.id)?;
    let budget = request.budget.clone();
    let (mut reader, repo) = reader(project, budget.clone())?;
    let branch = repo.branch.as_deref().expect("branch");
    if !valid_oid(request.history_tip, reader.oid_len, OidCase::Canonical)
        || request
            .rev
            .is_some_and(|r| !valid_oid(r, reader.oid_len, OidCase::Canonical))
    {
        return Err(Diagnostic::new(
            ErrorCode::InvalidRequest,
            "tip and rev must be full lowercase commit OIDs",
        ));
    }
    let guard = restore_guard(
        path,
        request.id,
        &current,
        &bound,
        request.history_tip,
        branch,
    );
    if guard != request.guard {
        return Err(Diagnostic::new(
            ErrorCode::GuardConflict,
            "item_restore guard changed or has the wrong revision kind",
        ));
    }
    let config = serde_json::to_value(config).expect("config");
    let history_start = budget.received.load(Ordering::Relaxed);
    if let Some(prior) = prior
        && let Some(previous) = &prior.inputs
        && config == previous.config
        && doc.revision() == previous.revision
        && branch == previous.branch
        && repo.head.as_deref() == Some(previous.head.as_str())
    {
        // Inspection has spent exactly what the ordinary retry spends before
        // its walk. A clean proof would receive the same immutable output:
        // preserve its byte-limit diagnostic without receiving or charging it.
        return Err(
            if prior.proof_bytes > budget.limit.saturating_sub(history_start) {
                failure(Failure::Limit("git_received"))
            } else {
                prior.diagnostic.clone()
            },
        );
    }
    *inputs = Some(RefusalInputs {
        config,
        revision: doc.revision(),
        branch: branch.into(),
        head: repo.head.clone().expect("HEAD"),
        retryable_failure: reader.retryable_failure.clone(),
        history_start,
    });
    reader.seed_restore(request.history_tip, path)?;
    let tip = reader
        .snapshot(request.history_tip, path, request.id)
        .map_err(failure)?;
    same_identity(&tip.state, &current)?;
    let mut assertion = Assertion {
        path: path.into(),
        id: request.id.into(),
        branch: branch.into(),
        baseline: (*tip.state).clone(),
        tip: request.history_tip.into(),
        verified: request.history_tip.into(),
        distance: 1,
        file_distance: usize::from(reader.changed.contains(request.history_tip)),
        source_files: 0,
        budget,
    };
    (assertion.distance, assertion.file_distance) =
        assertion.check_with(&mut reader, repo.head.as_deref())?;
    assertion.verified = repo.head.clone().expect("HEAD");
    if assertion.verified != request.history_tip {
        // HEAD-to-tip and tip-to-source are independent raw proofs. Keep the
        // HEAD prefix's file charge when starting selection at the supplied tip.
        let prefix = assertion
            .file_distance
            .saturating_sub(usize::from(reader.changed.contains(request.history_tip)));
        reader.seed_restore(request.history_tip, path)?;
        reader.file_offset = prefix;
    }
    if let Some(rev) = request.rev {
        reader
            .object("commit", rev, max_metadata())
            .map_err(|e| match e {
                Failure::Gap("missing_object") => Diagnostic::new(
                    ErrorCode::HistoryRevisionMissing,
                    "selected commit object is unavailable",
                ),
                e => failure(e),
            })?;
        reader.chain(request.history_tip, rev)?;
    } else if editable(&current) != editable(&tip.state) {
        return Err(Diagnostic::new(
            ErrorCode::HistoryChanged,
            "default requires live content to match the supplied tip",
        ));
    }
    let mut next = Some(request.history_tip.to_owned());
    let mut selected = None;
    for _ in 0..reader.walk_limit() {
        let Some(oid) = next.take() else { break };
        reader.visit(&oid).map_err(failure)?;
        let snap = reader.snapshot(&oid, path, request.id).map_err(failure)?;
        if snap.state.status == "absent" {
            return Err(Diagnostic::new(
                if request.rev.is_some() {
                    ErrorCode::HistoryLineageBoundary
                } else {
                    ErrorCode::HistoryNoPreviousVersion
                },
                "selection crosses an absent preimage",
            ));
        }
        same_identity(&snap.state, &current)?;
        if request.rev == Some(oid.as_str())
            || (request.rev.is_none() && editable(&snap.state) != editable(&tip.state))
        {
            selected = Some((oid, snap));
            break;
        }
        next = reader.parent(&oid).map_err(failure)?;
    }
    let (resolved, selected) = selected.ok_or_else(|| {
        if next.is_some() {
            return reader.walk_failure();
        }
        Diagnostic::new(
            if request.rev.is_some() {
                ErrorCode::HistoryRevisionUnreachable
            } else {
                ErrorCode::HistoryNoPreviousVersion
            },
            "no selectable snapshot in the bounded first-parent interval",
        )
    })?;
    assertion.source_files = reader.depths[&resolved]
        .1
        .saturating_sub(usize::from(reader.changed.contains(request.history_tip)));
    assertion.check_file_distance(assertion.file_distance)?;
    // Validate historical carrier/descendant support with the same set planner.
    let blob = selected.blob.as_deref().expect("present blob");
    let bytes = reader
        .object("blob", blob, MAX_FILE_BYTES as usize)
        .map_err(failure)?;
    let historical = Document::parse(
        std::str::from_utf8(&bytes)
            .map_err(|_| Diagnostic::new(ErrorCode::HistoryGap, "invalid UTF-8"))?,
    )?;
    let Target::Item { list, item } = historical.resolve(&Selector::Id {
        id: request.id.into(),
    })?
    else {
        unreachable!("item")
    };
    let content = selected.state.content.as_ref().expect("item content");
    crate::edit::rewrite_prerequisite(&historical, list, item)?;
    let Target::Item { list, item } = doc.resolve(&Selector::Id {
        id: request.id.into(),
    })?
    else {
        unreachable!("item")
    };
    crate::edit::rewrite_prerequisite(doc, list, item)?;
    let fields = |content: &str| -> Result<Value, Diagnostic> {
        let typed = schema::extract(content, &bound.schema)
            .map_err(|e| Diagnostic::new(ErrorCode::InvalidItem, e.join("; ")))?;
        let authored = schema::discover(content, &bound.schema)
            .map_err(|e| Diagnostic::new(ErrorCode::InvalidItem, e.join("; ")))?;
        Ok(json!({"fields":typed, "authored":authored}))
    };
    let current_fields = fields(current.content.as_ref().expect("content"))?;
    let selected_fields = fields(content)?;
    let response = json!({"resolved_rev":resolved,"history_tip":request.history_tip,
    "restore_guard":guard,"content":content, "current":current_fields,"selected":selected_fields});
    if sizes(&response, max_bytes() - ENVELOPE_RESERVE).is_none() {
        return Err(Diagnostic::new(
            ErrorCode::HistoryResourceLimit,
            "restore_response_bytes",
        ));
    }
    Ok(Prepared {
        op: crate::edit::Op::Set {
            collection: None,
            typed_guard: None,
            select: Selector::Id {
                id: request.id.into(),
            },
            guard: doc.target_revision(Target::Item { list, item }),
            part: None,
            content: json!(content),
            allow_drop: false,
        },
        equal: editable(&current) == editable(&selected.state),
        assertion,
        response,
    })
}

// Count without allocating escaped JSON. Pretty rows acquire four extra spaces
// per line when placed inside the response's transitions array.
#[derive(Default)]
struct Counter {
    bytes: usize,
    lines: usize,
    cap: usize,
}
impl Write for Counter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.bytes = self.bytes.saturating_add(bytes.len());
        self.lines += bytes.iter().filter(|b| **b == b'\n').count();
        if self.bytes > self.cap {
            return Err(std::io::Error::other("response budget"));
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn sizes(value: &impl Serialize, cap: usize) -> Option<(usize, usize)> {
    let mut compact = Counter {
        cap,
        ..Counter::default()
    };
    serde_json::to_writer(&mut compact, value).ok()?;
    let mut pretty = Counter {
        cap,
        ..Counter::default()
    };
    serde_json::to_writer_pretty(&mut pretty, value).ok()?;
    Some((compact.bytes, pretty.bytes + 4 * pretty.lines))
}

fn note(coverage: &mut Coverage, reason: &str) {
    coverage.complete = false;
    if coverage.boundary.is_none() {
        coverage.boundary = Some(reason.into());
    }
    // A bounded summary; states on each row retain individual gap reasons.
    if !coverage.diagnostics.iter().any(|v| v["reason"] == reason) {
        coverage
            .diagnostics
            .push(json!({"code": if reason.starts_with("history_") { reason }
            else { "history_gap" }, "reason": reason}));
    }
}

/// Keep the two unborn-HEAD inspection calls consistent with bounded reads.
fn head_inspection_error(coverage: &mut Coverage, error: GitError) -> Result<(), Diagnostic> {
    match error {
        GitError::OutputLimit(boundary) => {
            note(coverage, "history_resource_limit");
            coverage.boundary = Some(boundary.into());
        }
        GitError::Deadline => note(coverage, "git_deadline"),
        error => {
            return Err(Diagnostic::new(
                ErrorCode::HistoryUnavailable,
                error.to_string(),
            ));
        }
    }
    Ok(())
}

pub fn item_log(
    project: &Project,
    path: &str,
    collection: &str,
    id: &str,
) -> Result<Value, Diagnostic> {
    if id.is_empty() || collection.is_empty() || id.contains('\0') || collection.contains('\0') {
        return Err(Diagnostic::new(
            ErrorCode::InvalidRequest,
            "item-log requires a collection and stay ID",
        ));
    }
    if sizes(&(path, collection, id), max_bytes() - ENVELOPE_RESERVE).is_none() {
        return Err(Diagnostic::new(
            ErrorCode::HistoryResourceLimit,
            "response envelope exceeds response_bytes",
        ));
    }
    let budget = ReadBudget::new(max_bytes());
    let git = Git::new(project).bounded(budget.clone());
    let repo = Repo::inspect_with(git.clone(), project);
    let mut coverage = Coverage {
        complete: true,
        ..Coverage::default()
    };
    let mut transitions = vec![];
    let mut tip = repo.head.clone();
    let mut branch = repo.branch.clone();
    if budget.exceeded.lock().expect("budget mutex").is_some() {
        note(&mut coverage, "history_resource_limit");
        coverage.boundary = budget
            .exceeded
            .lock()
            .expect("budget mutex")
            .map(str::to_owned);
        tip = None;
        branch = None;
    } else if let Some(reason) = repo.error.as_ref().or(repo.layout.as_ref()) {
        return Err(Diagnostic::new(
            ErrorCode::HistoryUnavailable,
            reason.clone(),
        ));
    } else if repo.too_old {
        return Err(Diagnostic::new(
            ErrorCode::HistoryUnavailable,
            "Git 2.36 or later is required",
        ));
    }
    // A peeled HEAD lookup exits 1 for both an unborn ref and a missing tip
    // object. Preserve the raw OID when present; only a verified absent symbolic
    // reference is complete empty history.
    if coverage.complete && tip.is_none() {
        match git.inspect_limit(&["rev-parse", "-q", "--verify", "HEAD"], 128) {
            Ok(out) if out.ok() => {
                let raw = std::str::from_utf8(&out.stdout).unwrap_or("").trim();
                if !valid_oid(raw, raw.len(), OidCase::Canonical) {
                    return Err(Diagnostic::new(
                        ErrorCode::HistoryUnavailable,
                        "invalid raw HEAD",
                    ));
                }
                tip = Some(raw.to_owned());
            }
            Ok(out) if out.code == Some(1) => {
                let Some(reference) = branch.as_deref() else {
                    return Err(Diagnostic::new(
                        ErrorCode::HistoryUnavailable,
                        "unreadable detached HEAD",
                    ));
                };
                match git.inspect_limit(&["show-ref", "--verify", "--quiet", reference], 128) {
                    Ok(out) if out.code == Some(1) => {}
                    Err(error) => head_inspection_error(&mut coverage, error)?,
                    _ => {
                        return Err(Diagnostic::new(
                            ErrorCode::HistoryUnavailable,
                            "HEAD is not a verified unborn reference",
                        ));
                    }
                }
            }
            Err(error) => head_inspection_error(&mut coverage, error)?,
            _ => {
                return Err(Diagnostic::new(
                    ErrorCode::HistoryUnavailable,
                    "cannot pin HEAD",
                ));
            }
        }
    }
    let envelope = sizes(
        &(path, collection, id, &tip, &branch),
        max_bytes() - ENVELOPE_RESERVE,
    )
    .ok_or_else(|| {
        Diagnostic::new(
            ErrorCode::HistoryResourceLimit,
            "response envelope exceeds response_bytes",
        )
    })?;
    if coverage.complete
        && let Some(head) = &tip
    {
        let mut reader = Reader {
            git,
            budget: budget.clone(),
            retryable_failure: Arc::new(AtomicBool::new(false)),
            oid_len: head.len(),
            cache: BTreeMap::new(),
            commits: RefCell::new(BTreeMap::new()),
            order: vec![],
            path: String::new(),
            next_page: None,
            depths: BTreeMap::new(),
            changed: BTreeSet::new(),
            file_offset: 0,
            conservative: false,
            raw_fallback: false,
            restoring: false,
            aliases: BTreeMap::new(),
            snapshots: BTreeMap::new(),
            coverage,
        };
        if !valid_oid(head, head.len(), OidCase::Canonical) {
            return Err(Diagnostic::new(
                ErrorCode::HistoryUnavailable,
                "unsupported Git object format",
            ));
        }
        let result = read_history(&mut reader, head, path, id, envelope, &mut transitions);
        match result {
            Err(Failure::Limit(boundary)) => {
                note(&mut reader.coverage, "history_resource_limit");
                reader.coverage.boundary = Some(boundary.into());
            }
            Err(Failure::Gap(reason)) => note(&mut reader.coverage, reason),
            Ok(()) => {}
        }
        coverage = reader.coverage;
    } // Unborn HEAD is complete empty committed history, not an insertion.
    coverage.git_received_bytes = budget.received.load(Ordering::Relaxed);
    // Label repeated appearances only when older observed evidence establishes
    // an earlier incarnation. A gap resets that proof.
    let mut appeared = false;
    for row in transitions.iter_mut().rev() {
        if row.before.state.status == "gap" || row.after.state.status == "gap" {
            appeared = false;
        }
        if row.event == "appearance" && appeared {
            row.event = "reappearance";
        }
        appeared |= row.after.state.status == "present";
    }
    let mut body = json!({"status": "read", "path": path, "collection": collection, "id": id,
        "history_tip": tip, "branch": branch, "traversal": "first_parent", "follows_renames": false,
        "restore_guard": null, "coverage": coverage, "transitions": transitions});
    if let (Some(tip), Some(branch)) = (tip.as_deref(), branch.as_deref()) {
        let eligible = (|| {
            let doc = Document::parse(&project.read(path)?)?;
            let (bound, state) = current_bound(project, path, collection, &doc, id)?;
            if crate::commit::per_write(crate::schema::load_config(project)?.git.as_ref()).is_none()
            {
                return Err(Diagnostic::new(
                    ErrorCode::CommitRefused,
                    "restoration requires per-write mode",
                ));
            }
            no_pending(project, path, "restore")?;
            Ok::<_, Diagnostic>((
                restore_guard(path, id, &state, &bound, tip, branch),
                state.location,
            ))
        })();
        match eligible {
            Ok((guard, location)) => {
                body["restore_guard"] = json!(guard);
                body["current_location"] = json!(location);
            }
            Err(error) => body["restore_diagnostic"] = json!(error),
        }
    }
    // This final count includes the entire envelope and the API's ok field.
    body["ok"] = json!(true);
    finish_response(body)
}

/// Count the entire envelope as well as rows. If the response shape grows in a
/// future change, preserve complete rows and report a cutoff instead of panic.
fn finish_response(mut body: Value) -> Result<Value, Diagnostic> {
    loop {
        let mut compact = Counter {
            cap: max_bytes() - 1,
            ..Counter::default()
        };
        let mut pretty = Counter {
            cap: max_bytes() - 1,
            ..Counter::default()
        };
        let fits = serde_json::to_writer(&mut compact, &body).is_ok()
            && serde_json::to_writer_pretty(&mut pretty, &body).is_ok();
        if fits {
            let c = compact.bytes + 1;
            let p = pretty.bytes + 1;
            if body["coverage"]["compact_response_bytes"] == c
                && body["coverage"]["pretty_response_bytes"] == p
            {
                return Ok(body);
            }
            body["coverage"]["compact_response_bytes"] = json!(c);
            body["coverage"]["pretty_response_bytes"] = json!(p);
            continue;
        }
        let Some(row) = body["transitions"]
            .as_array_mut()
            .expect("transitions array")
            .pop()
        else {
            return Err(Diagnostic::new(
                ErrorCode::HistoryResourceLimit,
                "response envelope exceeds response_bytes",
            ));
        };
        if let Some((_, charged)) = sizes(&row, max_bytes()) {
            let retained = body["coverage"]["retained_detail_bytes"]
                .as_u64()
                .unwrap_or(0);
            body["coverage"]["retained_detail_bytes"] =
                json!(retained.saturating_sub(charged as u64));
        }
        body["coverage"]["complete"] = json!(false);
        body["coverage"]["boundary"] = json!("response_bytes");
        let diagnostics = body["coverage"]["diagnostics"]
            .as_array_mut()
            .expect("diagnostics array");
        if !diagnostics
            .iter()
            .any(|d| d["code"] == "history_resource_limit")
        {
            diagnostics.push(json!({"code":"history_resource_limit", "reason":"response_bytes"}));
        }
    }
}

fn read_history(
    reader: &mut Reader,
    tip: &str,
    path: &str,
    id: &str,
    envelope: (usize, usize),
    transitions: &mut Vec<Transition>,
) -> Result<(), Failure> {
    let shallow = reader.command(&["rev-parse", "--is-shallow-repository"], 64)?;
    reader.coverage.shallow = shallow == b"true\n";
    reader.seed(tip, path, false)?;
    // The full escaped envelope, including branch metadata, was charged before rows.
    let mut compact = envelope.0 + ENVELOPE_RESERVE;
    let mut pretty = envelope.1 + ENVELOPE_RESERVE;
    let mut expected = Some(tip.to_owned());
    let mut i = 0;
    loop {
        if i == reader.order.len() {
            if let Some(next) = reader.next_page.clone() {
                reader.page(&next)?;
            } else {
                break;
            }
        }
        let rev = reader.order[i].clone();
        reader.visit(&rev)?;
        i += 1;
        if expected.as_deref() != Some(rev.as_str()) {
            return Err(Failure::Gap("invalid_history_walk"));
        }
        let rev = rev.as_str();
        let bytes = reader.object("commit", rev, max_metadata())?;
        let commit = parse_commit(&bytes, reader.oid_len).map_err(Failure::Gap)?;
        let parent = commit.parents.first().copied();
        if !reader.raw_fallback {
            let next = reader.order.get(i).or(reader.next_page.as_ref());
            if next.is_some() && parent != next.map(String::as_str) {
                return Err(Failure::Gap("invalid_history_walk"));
            }
        }
        expected = parent.map(str::to_owned);
        let after = reader.observe(rev, path, id)?;
        let before = match parent {
            Some(p) => reader.observe(p, path, id)?,
            None => {
                reader.coverage.root_reached = true;
                Snapshot::absent()
            }
        };
        reader.coverage.commits_scanned += 1;
        for state in [&before.state, &after.state] {
            if state.status == "gap" {
                note(&mut reader.coverage, state.reason.unwrap_or("parse_gap"));
            }
        }
        let last = i == reader.order.len() && reader.next_page.is_none();
        if last && parent.is_some() && reader.coverage.shallow {
            note(&mut reader.coverage, "shallow_boundary");
        }
        let event = if before.state.status == "gap" || after.state.status == "gap" {
            "gap"
        } else if before.state.status == "absent" && after.state.status == "present" {
            "appearance"
        } else if before.state.status == "present" && after.state.status == "absent" {
            "deletion"
        } else if before.state.kind != after.state.kind {
            "kind_change"
        } else if before.state.content != after.state.content {
            "content_update"
        } else if before.state.location != after.state.location {
            "location_change"
        } else {
            "structural_only"
        };
        if (before.state.status == "absent" && after.state.status == "absent")
            || (before.state == after.state && before.mode == after.mode)
        {
            continue;
        }
        let row = Transition {
            commit: rev.into(),
            first_parent: parent.map(str::to_owned),
            before_rev: if before.state.status == "present" {
                parent.map(str::to_owned)
            } else {
                None
            },
            after_rev: (after.state.status == "present").then(|| rev.into()),
            event,
            integration: commit.parents.len() > 1,
            author: commit.author.into(),
            committer: commit.committer.into(),
            message: commit.message.into(),
            writer_session: None,
            before,
            after,
        };
        // This borrowed serialization precedes every response copy of cached
        // content. Counting distinct blobs alone cannot enforce this budget.
        let (c, p) = sizes(&row, max_bytes()).ok_or(Failure::Limit("response_bytes"))?;
        if compact + c + 1 > max_bytes() || pretty + p + 6 > max_bytes() {
            return Err(Failure::Limit("response_bytes"));
        }
        compact += c + 1;
        pretty += p + 6;
        reader.coverage.retained_detail_bytes += p;
        if reader.coverage.retained_detail_bytes > max_bytes() {
            return Err(Failure::Limit("retained_details"));
        }
        transitions.push(row);
    }
    if !reader.coverage.root_reached && reader.coverage.boundary.is_none() {
        note(&mut reader.coverage, "history_walk_incomplete");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_resource_limits() {
        assert_eq!(MAX_BYTES, 64 * 1024 * 1024);
        assert_eq!(MAX_METADATA, 256 * 1024);
        assert_eq!(MAX_COMMITS, 10_000);
        assert_eq!(MAX_WALK_COMMITS, 1_000_000);
    }

    #[test]
    fn an_unbudgeted_envelope_field_trims_rows_or_refuses_without_panicking() {
        // Isolate the override from other unit tests running in this process.
        #[cfg(debug_assertions)]
        if std::env::var("RIVET_TEST_HISTORY_BYTES").as_deref() != Ok("1048576") {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "history::tests::an_unbudgeted_envelope_field_trims_rows_or_refuses_without_panicking", "--nocapture"])
                .env("RIVET_TEST_HISTORY_BYTES", "1048576")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        #[cfg(debug_assertions)]
        assert_eq!(max_bytes(), 1024 * 1024);
        // Model a future field added after row accounting. Final validation
        // must still return valid capped JSON or a small explicit refusal.
        let body = json!({"ok":true,"coverage":Coverage::default(),
            "transitions":[{"content":"x".repeat(max_bytes() - ENVELOPE_RESERVE)}],
            "extra_metadata":"b".repeat(ENVELOPE_RESERVE * 2)});
        let out = finish_response(body).unwrap();
        assert_eq!(out["transitions"], json!([]));
        assert_eq!(out["coverage"]["boundary"], "response_bytes");
        assert!(serde_json::to_vec_pretty(&out).unwrap().len() < max_bytes());
        let body = json!({"coverage":Coverage::default(), "transitions":[],
            "extra_metadata":"b".repeat(max_bytes())});
        assert_eq!(
            finish_response(body).unwrap_err().code,
            ErrorCode::HistoryResourceLimit
        );
    }
}
