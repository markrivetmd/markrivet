//! Records source provenance for checkout, Cargo package and Git archive builds.
use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new("git");
    // An enclosing build process's Git overrides must not select another repository.
    for (name, _) in
        std::env::vars_os().filter(|(name, _)| name.to_string_lossy().starts_with("GIT_"))
    {
        cmd.env_remove(name);
    }
    let out = cmd.current_dir(dir).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn valid_commit(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn packaged_commit(dir: &Path) -> Option<String> {
    let bytes = std::fs::read(dir.join(".cargo_vcs_info.json")).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let sha = value.get("git")?.get("sha1")?.as_str()?;
    if !valid_commit(sha) {
        return None;
    }
    let dirty = match value.get("git")?.get("dirty") {
        Some(value) => value.as_bool()?,
        None => false,
    };
    Some(format!("{sha}{}", if dirty { "-dirty" } else { "" }))
}

pub(crate) fn build_commit(dir: &Path) -> String {
    println!("cargo:rerun-if-changed={}", dir.display());
    // Cargo's package metadata belongs to this crate even inside another checkout.
    if dir.join(".cargo_vcs_info.json").exists() {
        return packaged_commit(dir).unwrap_or_else(|| "unknown".into());
    }

    let workspace = dir.join("../..");
    // Also detect an archive becoming a checkout without any source edit.
    println!(
        "cargo:rerun-if-changed={}",
        workspace.join(".git").display()
    );
    let archival = workspace.join(".git_archival.txt");
    println!("cargo:rerun-if-changed={}", archival.display());
    // Git searches parent directories. Only use it with this workspace's own
    // checkout marker, including the .git file used by linked worktrees.
    let checkout = workspace.join(".git").exists()
        && dir.canonicalize().ok() == workspace.join("crates/markrivet-cli").canonicalize().ok()
        && git(&workspace, &["rev-parse", "--show-toplevel"])
            .and_then(|root| Path::new(&root).canonicalize().ok())
            == workspace.canonicalize().ok();
    if !checkout {
        return std::fs::read_to_string(archival)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|sha| valid_commit(sha))
            .unwrap_or_else(|| "unknown".into());
    }

    // The paths -dirty is judged on, so it is never stale.
    for path in ["Cargo.toml", "Cargo.lock", "crates"] {
        println!("cargo:rerun-if-changed={}", workspace.join(path).display());
    }
    let mut watched = vec![
        "HEAD".to_string(),
        "index".to_string(),
        "packed-refs".into(),
    ];
    if let Some(branch) = git(&workspace, &["symbolic-ref", "-q", "HEAD"]) {
        watched.push(branch);
    }
    for name in watched {
        if let Some(p) = git(&workspace, &["rev-parse", "--git-path", &name]) {
            println!("cargo:rerun-if-changed={}", workspace.join(p).display());
        }
    }
    match git(&workspace, &["rev-parse", "--verify", "HEAD^{commit}"]) {
        Some(sha) => {
            // Untracked files count: a new source file changes the build.
            let clean = git(
                &workspace,
                &[
                    "status",
                    "--porcelain",
                    "--",
                    "Cargo.toml",
                    "Cargo.lock",
                    "crates",
                ],
            )
            .is_some_and(|s| s.is_empty());
            if clean { sha } else { format!("{sha}-dirty") }
        }
        None => "unknown".into(),
    }
}

fn main() {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets it");
    println!("cargo:rerun-if-changed=build.rs");
    let commit = build_commit(Path::new(&manifest));
    println!("cargo:rustc-env=RIVET_BUILD_COMMIT={commit}");
}
