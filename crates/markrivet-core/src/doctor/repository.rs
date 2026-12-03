//! Repository observations are advisory, read-only, and independent of doctor's selectors.
use super::Scan;
use crate::commit::{Event, Outcome, RECEIPTS, SLOW_COMMIT_MS};
use crate::fs::Project;
use crate::git::{Git, ReadBudget, Repo};
use crate::schema::ProjectConfig;
use crate::{Diagnostic, ErrorCode};
use serde::Serialize;
use std::collections::BTreeSet;

const LIST_BYTES: usize = 16 * 1024 * 1024;
const RECEIPT_LINES: usize = 1000;
const INDEX_BYTES: u64 = 1024 * 1024;
const TRACKED_FILES: usize = 10_000;

#[derive(Serialize)]
pub struct Repository {
    tracked_files: usize,
    index_bytes: u64,
    bound_documents: usize,
    bound_document_share: Option<f64>,
    loose_objects: u64,
    packs: u64,
    gc_auto: i64,
    gc_auto_pack_limit: i64,
    git_ms: Timings,
}

#[derive(Default, Serialize)]
struct Timings {
    scanned_lines: usize,
    sample_limit: usize,
    samples: usize,
    unreadable_lines: usize,
    p50: Option<u64>,
    p95: Option<u64>,
    p99: Option<u64>,
}

fn inspect(git: &Git, args: &[&str], limit: usize) -> Result<Vec<u8>, Diagnostic> {
    match git.inspect_limit(args, limit) {
        Ok(out) if out.ok() => Ok(out.stdout),
        Ok(out) => Err(Diagnostic::new(
            ErrorCode::Io,
            out.failure("repository inspection"),
        )),
        Err(e) => Err(Diagnostic::new(ErrorCode::Io, e.to_string())),
    }
}

fn gc_limit(git: &Git, key: &str, default: i64) -> Result<i64, Diagnostic> {
    // Git's runner deliberately sets gc.auto=0 for every child. Inspect the
    // underlying file scopes so the maintenance advice reflects the store's
    // settings rather than that per-command safety override.
    match git.inspect_limit(&["config", "--int", "--show-scope", "--get-all", key], 4096) {
        Ok(out) if out.code == Some(1) => Ok(default),
        Ok(out) if out.ok() => {
            let mut value = default;
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let (scope, setting) = line.split_once('\t').ok_or_else(|| {
                    Diagnostic::new(ErrorCode::Io, format!("invalid {key} scope"))
                })?;
                if scope != "command" {
                    value = setting
                        .trim()
                        .parse()
                        .map_err(|_| Diagnostic::new(ErrorCode::Io, format!("invalid {key}")))?;
                }
            }
            Ok(value)
        }
        Ok(out) => Err(Diagnostic::new(ErrorCode::Io, out.failure(key))),
        Err(e) => Err(Diagnostic::new(ErrorCode::Io, e.to_string())),
    }
}

fn timings(project: &Project) -> Result<Timings, Diagnostic> {
    let mut result = Timings {
        sample_limit: RECEIPT_LINES,
        ..Timings::default()
    };
    let mut seen = BTreeSet::new();
    let mut samples = vec![];
    project.log_visit_reverse(RECEIPTS, |line| {
        result.scanned_lines += 1;
        match serde_json::from_slice::<Event>(line) {
            Ok(event) if seen.insert(event.op.clone()) => {
                if event.outcome == Outcome::Committed {
                    samples.push(event.git_ms);
                }
            }
            Ok(_) => {}
            Err(_) => result.unreadable_lines += 1,
        }
        result.scanned_lines < RECEIPT_LINES
    })?;
    samples.sort_unstable();
    result.samples = samples.len();
    let percentile =
        |p: usize| (!samples.is_empty()).then(|| samples[(samples.len() * p).div_ceil(100) - 1]);
    result.p50 = percentile(50);
    result.p95 = percentile(95);
    result.p99 = percentile(99);
    Ok(result)
}

fn read(project: &Project, config: &ProjectConfig) -> Result<Repository, Diagnostic> {
    let git = Git::new(project).bounded(ReadBudget::new(2 * LIST_BYTES));
    let repo = Repo::inspect_with(git, project);
    if let Some(reason) = repo.error.or(repo.layout) {
        return Err(Diagnostic::new(ErrorCode::Io, reason));
    }
    // Layout inspection restricts this to a normal repository rooted at the project.
    // Never follow an index symlink just to obtain its size.
    let index_bytes = match project.root.join(".git/index").symlink_metadata() {
        Ok(meta) if meta.is_file() => meta.len(),
        Ok(_) => {
            return Err(Diagnostic::new(
                ErrorCode::Io,
                ".git/index is not a regular file",
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => return Err(Diagnostic::new(ErrorCode::Io, format!(".git/index: {e}"))),
    };
    let listing = inspect(&repo.git, &["ls-files", "--cached", "-z"], LIST_BYTES)?;
    let paths: BTreeSet<_> = listing
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .collect();
    let archive_patterns = config.archive_patterns();
    let bound_documents = paths
        .iter()
        .filter(|p| {
            std::str::from_utf8(p).is_ok_and(|p| {
                crate::fs::is_document_path(std::path::Path::new(p))
                    && (config.live_member(p)
                        || crate::schema::matches_file_patterns(&archive_patterns, p))
            })
        })
        .count();
    let counts = inspect(&repo.git, &["count-objects", "-v"], 16 * 1024)?;
    let count = |key: &str| -> Result<u64, Diagnostic> {
        String::from_utf8_lossy(&counts)
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .and_then(|value| value.trim().parse().ok())
            .ok_or_else(|| {
                Diagnostic::new(ErrorCode::Io, format!("missing count-objects field {key}"))
            })
    };
    Ok(Repository {
        tracked_files: paths.len(),
        index_bytes,
        bound_documents,
        bound_document_share: (!paths.is_empty())
            .then(|| bound_documents as f64 / paths.len() as f64),
        loose_objects: count("count:")?,
        packs: count("packs:")?,
        gc_auto: gc_limit(&repo.git, "gc.auto", 6700)?,
        gc_auto_pack_limit: gc_limit(&repo.git, "gc.autoPackLimit", 50)?,
        git_ms: timings(project)?,
    })
}

pub(super) fn diagnose(scan: &mut Scan, project: &Project, config: &ProjectConfig) {
    match project.root.join(".git").symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        _ => {}
    }
    let report = match read(project, config) {
        Ok(report) => report,
        Err(d) => {
            scan.report.complete = false;
            scan.finding("repository_read", "error", (None, None, None), d,
                "make the repository, index, Git configuration and receipt log readable; repository statistics require a normal repository at the project root");
            return;
        }
    };
    if !scan.charge(&report) {
        return;
    }
    let summary = format!(
        "{} tracked files, {} index bytes, {} bound documents ({:.2}% of tracked files), {} loose objects, {} packs",
        report.tracked_files,
        report.index_bytes,
        report.bound_documents,
        report.bound_document_share.unwrap_or(0.0) * 100.0,
        report.loose_objects,
        report.packs
    );
    let index_fix = "move generated or unrelated files out of the store's tracked tree, or stop tracking them and add ignore rules; keep the document files";
    if (report.tracked_files >= TRACKED_FILES || report.index_bytes >= INDEX_BYTES)
        && report
            .bound_document_share
            .is_some_and(|share| share <= 0.1)
    {
        scan.finding(
            "repository_index_weight",
            "warning",
            (None, None, None),
            Diagnostic::new(
                ErrorCode::LimitExceeded,
                format!("{summary}; per-write commits rebuild the base tree's index; {index_fix}"),
            ),
            index_fix,
        );
    }
    if report.git_ms.p95.is_some_and(|ms| ms > SLOW_COMMIT_MS) {
        scan.finding("repository_slow_commit", "warning", (None, None, None),
            Diagnostic::new(ErrorCode::LimitExceeded, format!("{summary}; recent committed receipt git_ms p95 is {} ms (threshold {SLOW_COMMIT_MS} ms); reduce unrelated tracked files and inspect host load", report.git_ms.p95.unwrap())),
            "reduce unrelated tracked files and inspect host load; use the object counts to decide whether Git maintenance is due");
    }
    // These are maintenance indicators, not an emulation of gc --auto's sampling
    // or its exclusion of kept packs. A nonpositive setting disables that indicator.
    if (report.gc_auto > 0 && report.loose_objects > report.gc_auto as u64)
        || (report.gc_auto > 0
            && report.gc_auto_pack_limit > 0
            && report.packs > report.gc_auto_pack_limit as u64)
    {
        scan.finding("repository_gc_due", "warning", (None, None, None),
            Diagnostic::new(ErrorCode::LimitExceeded, format!("{summary}; counts exceed gc.auto={} or gc.autoPackLimit={}; schedule `git gc` while writers are idle; plumbing commits do not run gc --auto", report.gc_auto, report.gc_auto_pack_limit)),
            "schedule `git gc` while writers are idle; doctor never runs maintenance");
    }
    scan.report.repository = Some(report);
}
