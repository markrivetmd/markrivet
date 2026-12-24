//! A program that links markrivet-core instead of running `markrivet`: it
//! appends Markdown to one section of a document, and in a project with
//! per-write commits the engine commits it.
//!
//! ```sh
//! markrivet-example-host ROOT PATH HEADING MARKDOWN
//! ```
//!
//! It prints the engine's answer and exits with the engine's status.
use markrivet_core::{HELPER, Project, Request, Response, exec_helper, execute};
use serde_json::json;
use std::ffi::OsString;

fn main() {
    let args: Vec<OsString> = std::env::args_os().collect();
    // For a commit the engine runs this program again to start git. This has to
    // come first: without it that second copy would run the rest of `main`.
    if args.get(1).is_some_and(|a| a == HELPER) {
        exec_helper(&args[2..]);
    }

    let args: Option<Vec<&str>> = args.iter().skip(1).map(|a| a.to_str()).collect();
    let Some(&[root, path, heading, markdown]) = args.as_deref() else {
        fail("usage: markrivet-example-host ROOT PATH HEADING MARKDOWN");
    };
    let project = Project::open(root.as_ref()).unwrap_or_else(|e| fail(&e.to_string()));

    // The section's revision guards the write: if someone changes the section
    // between the two calls, the append is refused.
    let select = json!({"kind": "heading_path", "path": [heading]});
    let section = send(
        &project,
        &json!({"op": "get", "path": path, "select": select}).to_string(),
    );
    if section.exit != 0 {
        finish(&section);
    }
    let append = json!({
        "op": "append",
        "select": select,
        "guard": section.body["revision"],
        "content": markdown,
    });
    finish(&send(
        &project,
        &json!({
            "op": "write",
            "path": path,
            "message": format!("Append to {heading}"),
            "ops": [append],
        })
        .to_string(),
    ));
}

/// Run one request given as JSON text, the form a host receives or writes.
fn send(project: &Project, request: &str) -> Response {
    let request: Request = serde_json::from_str(request).unwrap_or_else(|e| fail(&e.to_string()));
    execute(Some(project), request)
}

fn finish(response: &Response) -> ! {
    println!("{}", response.body);
    std::process::exit(response.exit)
}

fn fail(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(1)
}
