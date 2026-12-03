//! Bounded, optional provenance on a refusal. Never changes the refusal itself.
use crate::document::{Document, Target};
use crate::fs::{MAX_FILE_BYTES, Project};
use crate::git::{Deadline, Git, ReadBudget};
use crate::git_object::{OidCase, parse_commit, valid_oid};
use crate::{CurrentWriter, Diagnostic, ErrorCode, Selector, revision_kind, schema};
use std::collections::BTreeMap;
use std::time::Duration;

const COMMITS: usize = 64;
const BYTES: usize = 32 * 1024 * 1024;
const METADATA: usize = 1024 * 1024;
const TIME: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub(crate) struct Witness {
    pub select: Selector,
    pub collection: Option<String>,
    pub current: String,
    pub document: String,
    pub path: Option<String>,
    pub section_bytes: Option<usize>,
}

// Like a parser's recorded site, this is internal evidence, not diagnostic
// equality or wire data. Parsing a historical blob must not leak evidence.
#[derive(Debug, Clone, Default)]
pub(crate) struct Evidence(pub Option<Witness>);
impl PartialEq for Evidence {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl Eq for Evidence {}

pub(crate) fn attribute(
    project: &Project,
    default_path: &str,
    mut error: Diagnostic,
) -> Diagnostic {
    if error.code == ErrorCode::GuardConflict {
        error.current_writer = lookup(project, default_path, &error);
    }
    error
}

/// Keep the owner of a cross-file guard internal: adding provenance must not
/// change the existing public diagnostic path (which may be absent).
pub(crate) fn at_path(mut error: Diagnostic, path: &str) -> Diagnostic {
    if let Some(witness) = &mut error.conflict.0 {
        witness.path = Some(path.into());
    }
    error
}

fn lookup(project: &Project, default_path: &str, error: &Diagnostic) -> Option<CurrentWriter> {
    let witness = error.conflict.0.as_ref()?;
    let path = witness
        .path
        .as_deref()
        .or(error.path.as_deref())
        .unwrap_or(default_path);
    // The planner's actual read, not a subsequent editor save, is the snapshot
    // to which the refusal refers. Uncommitted target changes have no origin.
    let source = project.read_target(path).ok()?;
    if Document::parse(&source).ok()?.revision() != witness.document {
        return None;
    }
    let git = Git::new(project)
        .within(Deadline::after(std::time::Instant::now(), TIME))
        .bounded(ReadBudget::new(BYTES));
    let head = git
        .inspect_limit(&["rev-parse", "--verify", "HEAD"], 128)
        .ok()?;
    if !head.ok() {
        return None;
    }
    let mut rev = std::str::from_utf8(&head.stdout).ok()?.trim().to_string();
    if !valid_oid(&rev, rev.len(), OidCase::Canonical) {
        return None;
    }
    let mut reader = Reader {
        git,
        cache: BTreeMap::new(),
    };
    // Native guards ignore configuration; typed guards must match both the
    // historical document and its historical binding/schema dependencies.
    if reader.revision(&rev, path, witness).ok()?? != witness.current {
        return None;
    }
    for _ in 0..COMMITS {
        let bytes = reader.object("commit", &rev, METADATA).ok()?;
        let commit = parse_commit(&bytes, rev.len()).ok()?;
        let changed = match commit.parents.first() {
            Some(parent) => {
                reader.revision(parent, path, witness).ok()?.as_deref()
                    != Some(witness.current.as_str())
            }
            None => true,
        };
        if changed {
            let (author, _, _) = identity(commit.author)?;
            let (_, time, _) = identity(commit.committer)?;
            return Some(CurrentWriter {
                commit: rev,
                author: author.into(),
                time,
                // Rivet-Op currently stores an operation id, not a session.
                // Do not infer a session from a creation field or caller text.
                session: None,
            });
        }
        rev = commit.parents.first()?.to_string();
    }
    None
}

fn identity(value: &str) -> Option<(&str, i64, &str)> {
    let (rest, zone) = value.rsplit_once(' ')?;
    let (author, time) = rest.rsplit_once(' ')?;
    if author.is_empty()
        || zone.len() != 5
        || !matches!(zone.as_bytes()[0], b'+' | b'-')
        || !zone.as_bytes()[1..].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    Some((author, time.parse().ok()?, zone))
}

struct Reader {
    git: Git,
    cache: BTreeMap<String, Vec<u8>>,
}

impl Reader {
    fn object(&self, kind: &str, oid: &str, limit: usize) -> Result<Vec<u8>, ()> {
        let size = self
            .git
            .inspect_limit(&["cat-file", "-s", oid], 64)
            .map_err(|_| ())?;
        if !size.ok() {
            return Err(());
        }
        let size: usize = std::str::from_utf8(&size.stdout)
            .map_err(|_| ())?
            .trim()
            .parse()
            .map_err(|_| ())?;
        if size > limit {
            return Err(());
        }
        let out = self
            .git
            .inspect_limit(&["cat-file", kind, oid], limit)
            .map_err(|_| ())?;
        if !out.ok() || out.stdout.len() != size {
            return Err(());
        }
        Ok(out.stdout)
    }

    fn blob(&mut self, rev: &str, path: &str) -> Result<Option<Vec<u8>>, ()> {
        let Some(entry) = crate::git::tree_entry(&self.git, rev, path).map_err(|_| ())? else {
            return Ok(None);
        };
        if !matches!(entry.mode.as_str(), "100644" | "100755") {
            return Err(());
        }
        if !self.cache.contains_key(&entry.oid) {
            let bytes = self.object("blob", &entry.oid, MAX_FILE_BYTES as usize)?;
            self.cache.insert(entry.oid.clone(), bytes);
        }
        Ok(self.cache.get(&entry.oid).cloned())
    }

    fn revision(&mut self, rev: &str, path: &str, witness: &Witness) -> Result<Option<String>, ()> {
        let Some(bytes) = self.blob(rev, path)? else {
            return Ok(None);
        };
        let doc = Document::parse(std::str::from_utf8(&bytes).map_err(|_| ())?).map_err(|_| ())?;
        if doc.write_blocker.is_some() {
            return Err(());
        }
        let bound = witness
            .collection
            .as_deref()
            .map(|name| {
                schema::bind_with(name, |parts| {
                    self.blob(rev, &format!(".rivet/{}", parts.join("/")))
                        .map_err(|_| {
                            Diagnostic::new(
                                ErrorCode::HistoryUnavailable,
                                "unreadable attribution dependency",
                            )
                        })
                })
                .map_err(|_| ())
            })
            .transpose()?;
        if let Some(bound) = bound {
            if !bound.config.selects(path) {
                return Err(());
            }
            return match revision_kind(&witness.current) {
                Some("record") => Ok(Some(schema::record_revision(&doc, path, &bound))),
                Some("collection") => schema::instance(&doc, &bound)
                    .map_err(|_| ())
                    .map(|inst| inst.map(|i| schema::collection_revision(&doc, &bound, &i))),
                Some("action") => {
                    let Selector::Id { id } = &witness.select else {
                        return Err(());
                    };
                    if !doc.ids.contains_key(id) {
                        return Ok(None);
                    }
                    let (list, item) =
                        schema::guarded_item(&doc, &bound, &schema::ItemLocator::Id(id.clone()))
                            .map_err(|_| ())?;
                    Ok(Some(schema::item_revision(&doc, &bound, list, item)))
                }
                _ => Err(()),
            };
        }
        let target = match doc.resolve(&witness.select) {
            Ok(target) => target,
            // A full heading path can disappear when only an ancestor was
            // renamed. That does not prove the guarded section was absent.
            Err(e)
                if e.code == ErrorCode::MissingSelector
                    && !matches!(witness.select, Selector::HeadingPath { .. }) =>
            {
                return Ok(None);
            }
            Err(_) => return Err(()),
        };
        if let Some(len) = witness.section_bytes {
            // A reused path may resolve to another child after an ancestor
            // rename. A second identical section also makes continuity
            // ambiguous. Equal-length section extents are disjoint, so the
            // candidate hashes together cover at most one blob's bytes.
            let matches = doc
                .sections
                .iter()
                .enumerate()
                .filter(|(_, section)| section.whole.len() == len)
                .filter(|(s, _)| doc.target_revision(Target::Section(*s)) == witness.current)
                .take(2)
                .count();
            let same = doc.target_revision(target) == witness.current;
            if matches != usize::from(same) {
                return Err(());
            }
        }
        // Document::revision and target_revision(Document) share the contract.
        Ok(Some(match target {
            Target::Document => doc.revision(),
            _ => doc.target_revision(target),
        }))
    }
}
