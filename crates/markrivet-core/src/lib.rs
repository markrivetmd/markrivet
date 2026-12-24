//! Source-preserving structural engine over Markdown files.
//!
//! This is the library behind the `markrivet` command. A program that links it
//! sends the same requests and gets the same answers without starting `markrivet`:
//! open a [`Project`], read a [`Request`] from JSON, and pass both to [`execute`].
//!
//! ```no_run
//! use markrivet_core::{HELPER, Project, Request, exec_helper, execute};
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
//!     if args.get(1).is_some_and(|a| a == HELPER) { exec_helper(&args[2..]) }
//!
//!     let project = Project::open(".".as_ref()).map_err(|e| e.to_string())?;
//!     let request: Request = serde_json::from_str(r#"{"op": "map", "path": "notes.md"}"#)?;
//!     let response = execute(Some(&project), request);
//!     println!("{}", response.body);
//!     std::process::exit(response.exit)
//! }
//! ```
//!
//! `examples/host` in the repository is a complete host that makes a committed
//! write.
//!
//! # Commit mode needs one line in `main`
//!
//! In a project whose `git.commit` is `per-write`, [`execute`] starts the git
//! calls that change refs or indexes through a second copy of the running
//! executable, with [`HELPER`] as its first argument. The `if` above hands that
//! copy to [`exec_helper`], which becomes git and does not return. Put it first
//! in `main`, before anything reads the arguments, writes output or starts a
//! thread.
//!
//! Without it the second copy runs the host's own `main` again and nothing is
//! committed. A `write` still lands, and answers `applied` with a `failed` commit.
//! A `move` lands in both files, and answers `pending` with exit status 3. Each
//! leaves a pending record that holds up later writes until it is settled. The
//! same happens where the running executable is not the host's own, such as a unit
//! test or a plugin loaded by another program. With per-write commits off, the copy starts only to finish a
//! commit left pending from when they were on.
//!
//! # Requests and responses
//!
//! Build a [`Request`] from JSON. Its variants hold types this page does not list;
//! a host never has to name them. The fields are those the CLI takes for the
//! same command, documented in [`docs/usage.md`], with these differences:
//!
//! - `op` names the command, with `_` for `-`: `{"op": "item_log", ...}`.
//! - A one-op write command such as `append` has no request of its own. Send
//!   `write` with one entry in `ops`.
//! - `analyze` takes the CLI's object under `query`. `export`, `drilldown`,
//!   `archive_copy`, `move`, `verify_delete` and `commit_pending` take it under
//!   `request`.
//!
//! Read the text straight into a `Request`, not through a
//! `serde_json::Value`, which drops a repeated field instead of refusing it. A
//! key repeated inside a mapping the request carries keeps its last value either
//! way, where the CLI refuses it. The CLI's limits on a request's size are its
//! own too: a host that takes requests from elsewhere sets its own.
//!
//! [`Response`] carries the object the CLI prints and its exit status. A refusal
//! is a `Response`, not an `Err` or a panic. If [`execute`] does panic, that is a
//! defect here, and a write may already have landed: read the file again before
//! any retry.
//!
//! # What is supported
//!
//! The items on this page, by these names. Everything else that compiles is hidden
//! from it, serves the `markrivet` command and this repository's tests, and can
//! change or go in any release without notice.
//!
//! [`docs/usage.md`]: https://github.com/markrivetmd/markrivet/blob/master/docs/usage.md
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
compile_error!("Rivet supports Linux and macOS; Windows is unsupported. See README.md: Platforms.");
#[doc(hidden)]
pub mod analytics;
#[doc(hidden)]
pub mod api;
#[doc(hidden)]
pub mod archive;
#[doc(hidden)]
pub mod citations;
#[doc(hidden)]
pub mod commit;
mod conflict;
#[doc(hidden)]
pub mod contract;
#[doc(hidden)]
pub mod delete_receipt;
#[doc(hidden)]
pub mod doctor;
#[doc(hidden)]
pub mod document;
#[doc(hidden)]
pub mod edit;
#[doc(hidden)]
pub mod editor_lock;
#[doc(hidden)]
pub mod find;
#[doc(hidden)]
pub mod fs;
#[doc(hidden)]
pub mod git;
mod git_object;
#[doc(hidden)]
pub mod history;
#[doc(hidden)]
pub mod markdown;
#[doc(hidden)]
pub mod markers;
mod native;
mod platform;
#[doc(hidden)]
pub mod prune_snapshot;
#[doc(hidden)]
pub mod ready;
#[doc(hidden)]
pub mod relocate;
#[doc(hidden)]
pub mod schema;
#[doc(hidden)]
pub mod status;
#[cfg(test)]
#[path = "../../test-support/mod.rs"]
mod test_support;
mod transaction;
#[doc(hidden)]
pub mod yaml;

// The supported surface. The modules are hidden, so an item is documented only by
// being named here.
pub use api::{AdoptExpect, GetRepresentation, Request, Response, execute};
pub use contract::{
    BlockerOrigin, CarrierBlocker, CurrentWriter, Diagnostic, ErrorCode, GuardScope,
    LockClearReason, MoveReason, Position, Relocated, SectionPart, Selector, Span,
};
pub use fs::Project;
pub use git::{HELPER, exec_helper};

#[doc(hidden)]
pub use contract::{REVISION_HEX, revision, revision_kind};
#[doc(hidden)]
pub use document::Document;
#[doc(hidden)]
pub use markdown::inspect;
