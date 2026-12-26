//! Clearing a git lock beside live git processes: a batch object reader that
//! has never had a child is passed over, and every other git, every reader
//! whose state cannot be read and every failed inspection keeps the lock.
use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

const LOCK: &str = ".git/index.lock";
/// A request answered from the index, not just the object store.
const INDEXED: &str = ":tracking/TRACKING_WIDGETS.md";

fn store(name: &str) -> Store {
    scan::shared();
    Store::new(name, "refuse")
}

/// A `git` in the store, without the `-c` and `GIT_CONFIG_NOSYSTEM` of the
/// fixtures' own git calls, which both keep the veto.
fn plain_git(s: &Store, args: &[&str]) -> Command {
    plain(s, Path::new("git"), args)
}

/// [`plain_git`], running `program`.
fn plain(s: &Store, program: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(&s.root)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", &s.home)
        .env("XDG_CONFIG_HOME", &s.home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    cmd
}

/// A live `cat-file` serving requests on its stdin.
struct Reader {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    mode: &'static str,
}

impl Reader {
    /// Started and past its start-up: it has answered a request.
    fn start(command: Command, mode: &'static str) -> Reader {
        Reader::asking(command, mode, "HEAD")
    }

    fn asking(mut command: Command, mode: &'static str, first: &str) -> Reader {
        let mut child = command.spawn().unwrap();
        let mut reader = Reader {
            stdin: child.stdin.take(),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            child,
            mode,
        };
        reader.answers(first);
        reader
    }

    fn alive(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    fn batch(s: &Store) -> Reader {
        Reader::start(plain_git(s, &["cat-file", "--batch"]), "--batch")
    }

    fn send(&mut self, object: &str) {
        let verb = if self.mode == "--batch-command" {
            "info "
        } else {
            ""
        };
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{verb}{object}").unwrap();
        stdin.flush().unwrap();
    }

    fn receive(&mut self) {
        let mut header = String::new();
        self.stdout.read_line(&mut header).unwrap();
        let fields: Vec<&str> = header.split_whitespace().collect();
        assert_eq!(fields.len(), 3, "{header:?}");
        if self.mode == "--batch" {
            let size: usize = fields[2].parse().unwrap();
            self.stdout.read_exact(&mut vec![0; size + 1]).unwrap();
        }
    }

    fn answers(&mut self, object: &str) {
        self.send(object);
        self.receive();
    }

    fn children(&self) -> String {
        let pid = self.child.id();
        std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).unwrap()
    }
}

impl Drop for Reader {
    // Killed, not closed: a failed assertion can leave it blocked in a hook.
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A live `update-ref --stdin` past `prepare`: it holds a ref lock and no
/// descriptor on the lock under test.
struct Writer(Child);

impl Writer {
    fn prepare(mut command: Command, branch: &str, head: &str) -> Writer {
        let mut writer = Writer(command.spawn().unwrap());
        let stdin = writer.0.stdin.as_mut().unwrap();
        writeln!(stdin, "start\nupdate refs/heads/{branch} {head}\nprepare").unwrap();
        stdin.flush().unwrap();
        let mut out = BufReader::new(writer.0.stdout.as_mut().unwrap());
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        out.read_line(&mut line).unwrap();
        assert!(line.contains("prepare"), "{branch}: {line}");
        writer
    }

    /// Closing stdin aborts the transaction, so git removes its own lock.
    fn finish(mut self) {
        drop(self.0.stdin.take());
        self.0.wait().unwrap();
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Shell that waits for `$HOME_DIR/<file>`, giving up after a while so a
/// failed test leaves nothing running.
fn until(file: &str) -> String {
    format!(
        "n=0; while [ ! -e $HOME_DIR/{file} ] && [ $n -lt 1000 ]; do sleep 0.02; n=$((n+1)); done"
    )
}

/// Everything a refused clear must leave as it was.
struct Kept {
    lock: Vec<u8>,
    index: Vec<u8>,
    widgets: String,
    docs: String,
    head: String,
}

impl Kept {
    fn of(s: &Store) -> Kept {
        Kept {
            lock: std::fs::read(s.root.join(LOCK)).unwrap(),
            index: std::fs::read(s.root.join(".git/index")).unwrap(),
            widgets: read(&s.root, WIDGETS),
            docs: read(&s.root, DOCS),
            head: s.head(),
        }
    }

    fn check(&self, s: &Store, case: &str) {
        assert_eq!(
            std::fs::read(s.root.join(LOCK)).unwrap(),
            self.lock,
            "{case}"
        );
        assert_eq!(
            std::fs::read(s.root.join(".git/index")).unwrap(),
            self.index,
            "{case}"
        );
        assert_eq!(read(&s.root, WIDGETS), self.widgets, "{case}");
        assert_eq!(read(&s.root, DOCS), self.docs, "{case}");
        assert_eq!(s.head(), self.head, "{case}");
    }
}

/// The unowned clear is refused for `reason` and changes nothing.
fn refused(s: &Store, request: &Value, extra: &[Var], reason: &str, case: &str) -> Value {
    let kept = Kept::of(s);
    let (code, out) = s.run("commit-pending", request.clone(), extra);
    assert_eq!(code, 2, "{case}: {out}");
    assert_eq!(out["error"]["code"], "clear_lock_refused", "{case}: {out}");
    assert_eq!(out["error"]["reason"], reason, "{case}: {out}");
    kept.check(s, case);
    out
}

fn cleared(s: &Store, request: &Value, case: &str) {
    let (code, out) = s.run("commit-pending", request.clone(), &[]);
    assert_eq!(code, 0, "{case}: {out}");
    assert_eq!(out["cleared"], LOCK, "{case}: {out}");
    assert!(!s.root.join(LOCK).exists(), "{case}");
}

fn wait_for(path: &Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !path.exists() {
        assert!(std::time::Instant::now() < deadline, "{}", path.display());
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Configure `body` as the repository's fsmonitor hook.
fn fsmonitor(s: &Store, body: &str) {
    let (_, path) = s.script(
        "fsmonitor",
        &body.replace("$HOME_DIR", &s.home.display().to_string()),
    );
    s.git(&["config", "core.fsmonitor", &path]);
}

#[test]
fn commit_clear_unowned_lock_passes_live_batch_readers() {
    let s = store("veto-readers");
    let ids = s.items();
    let guards: Vec<_> = ids
        .iter()
        .map(|id| item_guard(&s.root, WIDGETS, id))
        .collect();
    let foreign = s.root.join(".git/refs/heads/other.lock");
    std::fs::write(&foreign, "foreign\n").unwrap();
    let widgets = read(&s.root, WIDGETS);
    let docs = read(&s.root, DOCS);
    let head = s.head();
    for mode in ["--batch", "--batch-check", "--batch-command"] {
        let mut reader = Reader::start(plain_git(&s, &["cat-file", mode]), mode);
        reader.answers(INDEXED);
        let request = unowned_lock_request(&s, LOCK, 31);
        cleared(&s, &request, mode);
        reader.answers("HEAD");
        assert!(reader.alive(), "{mode}");
    }
    assert_eq!(std::fs::read(&foreign).unwrap(), b"foreign\n");
    assert_eq!(read(&s.root, WIDGETS), widgets);
    assert_eq!(read(&s.root, DOCS), docs);
    assert_eq!(s.head(), head);
    for (id, guard) in ids.iter().zip(&guards) {
        assert_eq!(item_guard(&s.root, WIDGETS, id), *guard);
    }
}

#[test]
fn commit_clear_lock_with_op_passes_a_live_batch_reader() {
    scan::shared();
    let (s, op, identity) = proc_lock_fixture("veto-reader-op");
    let ids = s.items();
    let widgets = read(&s.root, WIDGETS);
    let head = s.head();
    let mut reader = Reader::batch(&s);
    let out = s.recover(
        json!({"clear_lock": LOCK, "identity": identity, "op": op}),
        &[],
    );
    assert_eq!(one_result(&out)["result"], "committed", "{out}");
    assert!(!s.root.join(LOCK).exists());
    assert_eq!(s.since(&head).len(), 1);
    assert_eq!(read(&s.root, WIDGETS), widgets);
    assert_eq!(s.items(), ids);
    reader.answers("HEAD");
}

#[test]
fn commit_clear_unowned_lock_vetoes_git_that_is_not_a_plain_reader() {
    let s = store("veto-lookalikes");
    s.git(&["config", "alias.reader", "cat-file --batch"]);
    let request = unowned_lock_request(&s, LOCK, 31);
    let configured = plain_git(&s, &["-c", "core.abbrev=12", "cat-file", "--batch"]);
    let alias = plain_git(&s, &["reader"]);
    let mut environment = plain_git(&s, &["cat-file", "--batch"]);
    environment.env("GIT_CONFIG_COUNT", "0");
    let textconv = plain_git(&s, &["cat-file", "--batch", "--textconv"]);
    // `--textconv` takes the path to convert by after the object.
    let with_path = format!("{INDEXED} tracking/TRACKING_WIDGETS.md");
    for (case, command, first) in [
        ("-c", configured, "HEAD"),
        ("alias", alias, "HEAD"),
        ("environment", environment, "HEAD"),
        ("textconv", textconv, with_path.as_str()),
    ] {
        let mut live = Reader::asking(command, "--batch", first);
        refused(&s, &request, &[], "live_git_process", case);
        assert!(live.alive(), "{case}");
    }
    cleared(&s, &request, "all gone");
}

#[test]
fn commit_clear_unowned_lock_vetoes_a_reader_holding_the_lock_or_beside_a_writer() {
    let s = store("veto-reader-plus");
    let request = unowned_lock_request(&s, LOCK, 31);
    let mut holding = plain_git(&s, &["cat-file", "--batch"]);
    holding.stderr(std::fs::File::open(s.root.join(LOCK)).unwrap());
    let holding = Reader::start(holding, "--batch");
    refused(&s, &request, &[], "lock_in_use", "holding");
    drop(holding);

    let _reader = Reader::batch(&s);
    let head = s.head();
    let command = plain_git(&s, &["update-ref", "--stdin"]);
    let writer = Writer::prepare(command, "other", &head);
    refused(&s, &request, &[], "live_git_process", "beside a writer");
    writer.finish();
}

#[test]
fn commit_clear_unowned_lock_vetoes_a_reader_running_or_having_run_a_hook() {
    let s = store("veto-hook");
    let request = unowned_lock_request(&s, LOCK, 31);
    let wait = until("hook.go");
    fsmonitor(&s, &format!("touch $HOME_DIR/hook.started\n{wait}"));
    let mut reader = Reader::batch(&s);
    reader.send(INDEXED);
    wait_for(&s.home.join("hook.started"));
    assert_ne!(reader.children().trim(), "");
    refused(&s, &request, &[], "live_git_process", "hook running");
    std::fs::write(s.home.join("hook.go"), "").unwrap();
    reader.receive();
    assert_eq!(reader.children().trim(), "");
    refused(&s, &request, &[], "live_git_process", "hook returned");
}

#[test]
fn commit_clear_unowned_lock_vetoes_a_reader_whose_hook_left_a_worker() {
    let s = store("veto-hook-worker");
    let request = unowned_lock_request(&s, LOCK, 31);
    // The worker is reparented: the reader has no child, and it lives on.
    let wait = until("worker.go");
    fsmonitor(
        &s,
        &format!("({wait}; touch $HOME_DIR/worker.done) >/dev/null 2>&1 </dev/null &"),
    );
    let mut reader = Reader::batch(&s);
    reader.answers(INDEXED);
    assert_eq!(reader.children().trim(), "");
    refused(&s, &request, &[], "live_git_process", "worker left");
    let done = s.home.join("worker.done");
    assert!(!done.exists(), "the worker outlived the refusal");
    std::fs::write(s.home.join("worker.go"), "").unwrap();
    wait_for(&done);
    reader.answers("HEAD");
}

#[test]
fn commit_clear_unowned_lock_vetoes_a_reader_that_ignores_sigchld() {
    use std::os::unix::process::CommandExt;
    let s = store("veto-sigchld");
    let request = unowned_lock_request(&s, LOCK, 31);
    let mut command = plain_git(&s, &["cat-file", "--batch"]);
    // SAFETY: signal() is async-signal-safe. Ignored dispositions survive exec.
    unsafe {
        command.pre_exec(|| {
            libc::signal(libc::SIGCHLD, libc::SIG_IGN);
            Ok(())
        });
    }
    let _reader = Reader::start(command, "--batch");
    refused(&s, &request, &[], "live_git_process", "SIGCHLD ignored");
}

#[test]
fn commit_clear_unowned_lock_vetoes_a_reader_it_cannot_read() {
    let s = store("veto-unreadable");
    let request = unowned_lock_request(&s, LOCK, 31);
    let _reader = Reader::batch(&s);
    for fault in [
        "lock_proc_cmdline",
        "lock_proc_environ",
        "lock_proc_status",
        "lock_proc_children",
        "lock_proc_stat",
    ] {
        let vars = [("RIVET_TEST_FAULT", fault.to_string())];
        refused(&s, &request, &vars, "live_git_process", fault);
    }
    cleared(&s, &request, "readable");
}

#[test]
fn commit_clear_unowned_lock_reports_a_failed_inspection_as_process_unknown() {
    let s = store("veto-uninspectable");
    let request = unowned_lock_request(&s, LOCK, 31);
    for fault in [
        "lock_proc_self_fd",
        "lock_proc_list",
        "lock_proc_entry",
        "lock_proc_fds",
        "lock_proc_fds=EINVAL",
        "lock_proc_fds=EPERM",
    ] {
        let vars = [("RIVET_TEST_FAULT", fault.to_string())];
        let out = refused(&s, &request, &vars, "process_unknown", fault);
        let message = out["error"]["message"].as_str().unwrap();
        assert!(
            message.starts_with("cannot inspect /proc for lock use: "),
            "{fault}: {out}"
        );
    }
    cleared(&s, &request, "inspectable");
}

/// A private copy of the real git binary in `<home>/<dir>`, free to replace.
/// `cp` writes it, so no fork of this process inherits a descriptor open for
/// writing that would make running it `ETXTBSY`.
fn copied_git(s: &Store, dir: &str) -> PathBuf {
    let exec_path = s.git(&["--exec-path"]);
    let bin = s.home.join(dir);
    std::fs::create_dir(&bin).unwrap();
    let copy = bin.join("git");
    let status = Command::new("cp")
        .arg(Path::new(exec_path.trim()).join("git"))
        .arg(&copy)
        .status()
        .unwrap();
    assert!(status.success());
    copy
}

/// Take the binary from under whatever runs it: `removed` unlinks it, and
/// `upgraded` does as a package manager does, keeping the old file under a
/// backup link and renaming a new one over the name.
fn take_away(binary: &Path, how: &str, pid: u32) {
    if how == "removed" {
        std::fs::remove_file(binary).unwrap();
    } else {
        let new = binary.with_extension("new");
        std::fs::hard_link(binary, binary.with_extension("old")).unwrap();
        std::fs::write(&new, "the next release\n").unwrap();
        std::fs::rename(&new, binary).unwrap();
    }
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).unwrap();
    assert_eq!(exe.file_name().unwrap(), "git (deleted)", "{how}");
}

#[test]
fn commit_clear_unowned_lock_vetoes_a_writer_whose_binary_was_replaced() {
    let s = store("veto-replaced-writer");
    let request = unowned_lock_request(&s, LOCK, 31);
    let head = s.head();
    for how in ["removed", "upgraded"] {
        let binary = copied_git(&s, how);
        let command = plain(&s, &binary, &["update-ref", "--stdin"]);
        let mut writer = Writer::prepare(command, how, &head);
        let pid = writer.0.id();
        take_away(&binary, how, pid);
        let out = refused(&s, &request, &[], "live_git_process", how);
        let message = out["error"]["message"].as_str().unwrap();
        assert!(message.contains(&format!("git process {pid} ")), "{out}");
        assert!(writer.0.try_wait().unwrap().is_none(), "{how}");
        writer.finish();
    }
    cleared(&s, &request, "writers gone");
}

#[test]
fn commit_clear_unowned_lock_vetoes_a_reader_whose_binary_was_replaced() {
    let s = store("veto-replaced-reader");
    for how in ["removed", "upgraded"] {
        let binary = copied_git(&s, how);
        let command = plain(&s, &binary, &["cat-file", "--batch"]);
        let mut reader = Reader::start(command, "--batch");
        // The copy is passed over while its binary is in place.
        cleared(&s, &unowned_lock_request(&s, LOCK, 31), how);
        let request = unowned_lock_request(&s, LOCK, 31);
        take_away(&binary, how, reader.child.id());
        refused(&s, &request, &[], "live_git_process", how);
        reader.answers("HEAD");
        drop(reader);
        cleared(&s, &request, how);
    }
}

/// A process the test kills and reaps.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A `sleep` that holds the lock open on its stderr, descriptor 2.
fn holder(s: &Store) -> Running {
    let lock = std::fs::File::open(s.root.join(LOCK)).unwrap();
    Running(
        Command::new("sleep")
            .arg("60")
            .stderr(lock)
            .spawn()
            .unwrap(),
    )
}

/// A writer working outside the repository, which it names by `GIT_DIR`, so
/// every fact about a git is read before it is seen to be inside.
fn outside(s: &Store, program: &Path, branch: &str) -> Writer {
    let mut command = plain(s, program, &["update-ref", "--stdin"]);
    command
        .current_dir(&s.home)
        .env("GIT_DIR", s.root.join(".git"));
    Writer::prepare(command, branch, &s.head())
}

/// [`outside`], with its binary renamed aside while it runs.
fn renamed(s: &Store, branch: &str) -> Writer {
    let binary = copied_git(s, branch);
    let writer = outside(s, &binary, branch);
    std::fs::rename(&binary, binary.with_extension("old")).unwrap();
    let exe = std::fs::read_link(format!("/proc/{}/exe", writer.0.id())).unwrap();
    assert_eq!(exe.file_name().unwrap(), "git.old");
    writer
}

fn faults(spec: String) -> [Var; 1] {
    [("RIVET_TEST_FAULT", spec)]
}

/// The clear is refused as `process_unknown`, naming what could not be read.
fn unknown(s: &Store, request: &Value, spec: String, names: &str) {
    let out = refused(s, request, &faults(spec.clone()), "process_unknown", &spec);
    let message = out["error"]["message"].as_str().unwrap();
    assert!(
        message.starts_with("cannot inspect /proc for lock use: ") && message.contains(names),
        "{spec}: {out}"
    );
}

/// A fresh lock is cleared under `spec`.
fn cleared_with(s: &Store, request: &Value, spec: String) {
    let (code, out) = s.run("commit-pending", request.clone(), &faults(spec.clone()));
    assert_eq!(code, 0, "{spec}: {out}");
    assert_eq!(out["cleared"], LOCK, "{spec}: {out}");
    assert!(!s.root.join(LOCK).exists(), "{spec}");
}

/// A pause point of one process of the scan.
fn scan_pause(s: &Store, point: &str, pid: u32) -> Pause {
    Pause::new(
        &s.root,
        Box::leak(format!("{point}.{pid}").into_boxed_str()),
    )
}

/// Field `n` of `/proc/<pid>/stat`, counted from the state (3).
fn stat_field(pid: u32, n: usize) -> String {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let (_, rest) = stat.rsplit_once(") ").unwrap();
    rest.split_whitespace().nth(n - 3).unwrap().to_string()
}

fn until_true(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "{what}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn commit_clear_unowned_lock_vetoes_a_writer_renamed_aside() {
    let s = store("veto-renamed-writer");
    let request = unowned_lock_request(&s, LOCK, 31);
    let binary = copied_git(&s, "renamed");
    let command = plain(&s, &binary, &["update-ref", "--stdin"]);
    let mut writer = Writer::prepare(command, "renamed", &s.head());
    let pid = writer.0.id();
    std::fs::rename(&binary, binary.with_extension("old")).unwrap();
    let out = refused(&s, &request, &[], "live_git_process", "renamed");
    let message = out["error"]["message"].as_str().unwrap();
    assert!(message.contains(&format!("git process {pid} ")), "{out}");
    assert!(writer.0.try_wait().unwrap().is_none());
    writer.finish();
    cleared(&s, &request, "writer gone");
}

#[test]
fn commit_clear_unowned_lock_vetoes_a_reader_renamed_aside() {
    let s = store("veto-renamed-reader");
    let binary = copied_git(&s, "renamed");
    let command = plain(&s, &binary, &["cat-file", "--batch"]);
    let mut reader = Reader::start(command, "--batch");
    cleared(&s, &unowned_lock_request(&s, LOCK, 31), "in place");
    let request = unowned_lock_request(&s, LOCK, 31);
    std::fs::rename(&binary, binary.with_extension("old")).unwrap();
    refused(&s, &request, &[], "live_git_process", "renamed");
    reader.answers("HEAD");
    drop(reader);
    cleared(&s, &request, "reader gone");
}

#[test]
fn commit_clear_unowned_lock_reports_each_unreadable_fact_as_process_unknown() {
    let s = store("veto-facts-unknown");
    let request = unowned_lock_request(&s, LOCK, 31);
    let writer = outside(&s, Path::new("git"), "facts");
    let pid = writer.0.id();
    refused(&s, &request, &[], "live_git_process", "readable");
    for (fact, errnos) in [
        ("exe", ["EINVAL", "EPERM"]),
        ("cwd", ["EINVAL", "EACCES"]),
        ("cmdline", ["EINVAL", "EACCES"]),
        ("environ", ["EINVAL", "EACCES"]),
    ] {
        for errno in errnos {
            let spec = format!("lock_proc_{fact}.{pid}={errno}");
            unknown(&s, &request, spec, &format!("process {pid} {fact}: "));
        }
    }
    writer.finish();

    // `argv[0]` is read only where `exe` does not already name git.
    let writer = renamed(&s, "argv0");
    let pid = writer.0.id();
    for errno in ["EINVAL", "EACCES"] {
        let spec = format!("lock_proc_argv0.{pid}={errno}");
        unknown(&s, &request, spec, &format!("process {pid} cmdline: "));
    }
    writer.finish();

    let held = holder(&s);
    let pid = held.0.id();
    // `EACCES` too: this process's `exe` can be read.
    for errno in ["EINVAL", "EPERM", "EACCES"] {
        let spec = format!("lock_proc_fd_stat.{pid}.2={errno}");
        unknown(&s, &request, spec, &format!("process {pid} fd 2: "));
    }
    drop(held);
    cleared(&s, &request, "all gone");
}

#[test]
fn commit_clear_unowned_lock_passes_over_what_has_exited() {
    let s = store("veto-facts-departed");
    // The injected errnos stand for a process or descriptor gone meanwhile.
    let writer = outside(&s, Path::new("git"), "facts");
    let pid = writer.0.id();
    for fact in ["exe", "cwd", "cmdline", "environ"] {
        for errno in ["ENOENT", "ESRCH"] {
            let request = unowned_lock_request(&s, LOCK, 31);
            cleared_with(&s, &request, format!("lock_proc_{fact}.{pid}={errno}"));
        }
    }
    writer.finish();

    let writer = renamed(&s, "argv0");
    let pid = writer.0.id();
    for errno in ["ENOENT", "ESRCH"] {
        let request = unowned_lock_request(&s, LOCK, 31);
        cleared_with(&s, &request, format!("lock_proc_argv0.{pid}={errno}"));
    }
    writer.finish();

    for errno in ["ENOENT", "ESRCH"] {
        let request = unowned_lock_request(&s, LOCK, 31);
        let held = holder(&s);
        let pid = held.0.id();
        cleared_with(&s, &request, format!("lock_proc_fd_stat.{pid}.2={errno}"));
    }

    // One descriptor gone is not the process gone.
    let request = unowned_lock_request(&s, LOCK, 31);
    let held = holder(&s);
    let spec = format!("lock_proc_fd_stat.{}.0=ENOENT", held.0.id());
    refused(
        &s,
        &request,
        &faults(spec),
        "lock_in_use",
        "another descriptor",
    );
}

#[test]
fn commit_clear_unowned_lock_passes_a_git_that_exits_under_the_scan() {
    let s = store("veto-exits");
    let request = unowned_lock_request(&s, LOCK, 31);
    let mut writer = outside(&s, Path::new("git"), "exits");
    let pid = writer.0.id();
    let pause = scan_pause(&s, "lock_proc_environ_read", pid);
    let clear = pause.wait_for(s.spawn("commit-pending", &request, &[pause.env()]));
    // Killed and not reaped: its `environ` now answers `EACCES`.
    writer.0.kill().unwrap();
    until_true("zombie", || stat_field(pid, 3) == "Z");
    pause.release();
    let (code, out) = finish(clear);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out["cleared"], LOCK, "{out}");
}

#[test]
fn commit_clear_unowned_lock_names_a_git_by_argv0_when_exe_is_refused() {
    let s = store("veto-exe-refused");
    let request = unowned_lock_request(&s, LOCK, 31);
    let writer = outside(&s, Path::new("git"), "refused");
    let spec = format!("lock_proc_exe.{}=EACCES", writer.0.id());
    refused(&s, &request, &faults(spec), "live_git_process", "writer");
    writer.finish();

    // With no link to check, a batch reader is not passed over.
    let reader = Reader::batch(&s);
    let spec = format!("lock_proc_exe.{}=EACCES", reader.child.id());
    refused(&s, &request, &faults(spec), "live_git_process", "reader");
    drop(reader);

    // The kernel refuses the whole process: its descriptors too.
    let held = holder(&s);
    let pid = held.0.id();
    let spec = format!("lock_proc_exe.{pid}=EACCES,lock_proc_fd_stat.{pid}.2=EACCES");
    cleared_with(&s, &request, spec);
}

#[test]
fn commit_clear_unowned_lock_keeps_a_lock_over_an_unresolved_repository_name() {
    let s = store("veto-selectors");
    let request = unowned_lock_request(&s, LOCK, 31);
    let writer = outside(&s, Path::new("git"), "environment");
    let pid = writer.0.id();
    for errno in ["EINVAL", "EACCES"] {
        let spec = format!("lock_proc_resolve.{pid}={errno}");
        unknown(&s, &request, spec, &format!("process {pid} path: "));
    }
    // Naming nothing is not naming this repository.
    cleared_with(&s, &request, format!("lock_proc_resolve.{pid}=ENOENT"));
    writer.finish();

    let request = unowned_lock_request(&s, LOCK, 31);
    let git_dir = s.root.join(".git").display().to_string();
    let mut command = plain(
        &s,
        Path::new("git"),
        &["--git-dir", &git_dir, "update-ref", "--stdin"],
    );
    command.current_dir(&s.home);
    let writer = Writer::prepare(command, "argument", &s.head());
    let pid = writer.0.id();
    refused(&s, &request, &[], "live_git_process", "resolved");
    let spec = format!("lock_proc_resolve.{pid}=EINVAL");
    unknown(&s, &request, spec, &format!("process {pid} path: "));
    writer.finish();
}

/// A process that `argv[0]` makes a git, working outside the repository, with
/// these arguments and variables and nothing else that names one. It is a
/// shell waiting on its stdin, which ignores the arguments.
fn named_git(s: &Store, args: &[&str], env: &[(&str, &Path)]) -> Running {
    use std::os::unix::process::CommandExt;
    let mut command = Command::new("sh");
    command
        .arg0("git")
        .args(["-c", "read line", "sh"])
        .args(args)
        .current_dir(&s.home)
        .env_clear()
        .envs(env.iter().copied())
        .stdin(Stdio::piped());
    Running(command.spawn().unwrap())
}

#[test]
fn commit_clear_unowned_lock_reads_every_way_a_git_names_the_repository() {
    let s = store("veto-selector-forms");
    let request = unowned_lock_request(&s, LOCK, 31);
    let root = s.root.display().to_string();
    let joined = |option: &str| format!("{option}={root}");
    let (git_dir, work_tree) = (joined("--git-dir"), joined("--work-tree"));
    let arguments: [&[&str]; 5] = [
        &["-C", &root],
        &["--git-dir", &root],
        &[&git_dir],
        &["--work-tree", &root],
        &[&work_tree],
    ];
    let variables = ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"];
    let mut forms: Vec<(String, &[&str], Option<&str>)> = arguments
        .iter()
        .map(|args| (args.join(" "), *args, None))
        .collect();
    forms.extend(variables.map(|name| (name.to_string(), &[][..], Some(name))));
    // One at a time: a scan reports the first git it finds.
    for (form, args, variable) in forms {
        let env: Vec<(&str, &Path)> = variable
            .map(|name| (name, s.root.as_path()))
            .into_iter()
            .collect();
        let git = named_git(&s, args, &env);
        let pid = git.0.id();
        refused(&s, &request, &[], "live_git_process", &form);
        let spec = format!("lock_proc_resolve.{pid}=EINVAL");
        unknown(&s, &request, spec, &format!("process {pid} path: "));
    }
    cleared(&s, &request, "all gone");
}

#[test]
fn commit_clear_unowned_lock_reports_an_unreadable_final_stat() {
    let s = store("veto-final-stat");
    let request = unowned_lock_request(&s, LOCK, 31);
    // Holds nothing: only the read that would let the look count fails.
    let idle = Running(Command::new("sleep").arg("60").spawn().unwrap());
    let pid = idle.0.id();
    let spec = format!("lock_proc_after.{pid}=EPERM");
    unknown(&s, &request, spec.clone(), &format!("process {pid} stat: "));
    // A process `hidepid` closes has no `stat` to read, and is not asked.
    let hidden = "lock_proc_fds=EPERM,lock_proc_hidepid,lock_proc_pid_stat=EPERM";
    cleared_with(&s, &request, format!("{hidden},{spec}"));
}

/// The script a private copy of `python3` named `git` runs when started as
/// `git cat-file --batch`: idle, with a second thread while asked for one.
const THREADED_READER: &str = r#"
import os, threading, time
home = os.environ["HOME"]
extra, stop = None, threading.Event()
def grow():
    global extra
    stop.clear()
    extra = threading.Thread(target=stop.wait)
    extra.start()
if os.path.exists(home + "/two"):
    grow()
print("ready", flush=True)
# Ends by itself after a minute, should the test be killed and leave it.
until = time.monotonic() + 60
while time.monotonic() < until:
    if extra is None and os.path.exists(home + "/grow"):
        grow()
    if extra is not None and os.path.exists(home + "/shrink"):
        stop.set()
        extra.join()
        extra = None
        os.remove(home + "/shrink")
    time.sleep(0.005)
# The second thread waits for ever: end the process, not just this thread.
os._exit(0)
"#;

/// A copy of the running `python3`, named `git`, or `None` where there is no
/// `python3` or a copy of it does not start.
fn python_named_git(s: &Store) -> Option<PathBuf> {
    let real = Command::new("python3")
        .args([
            "-c",
            "import os, sys; print(os.path.realpath(sys.executable))",
        ])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let bin = s.home.join("python");
    std::fs::create_dir_all(&bin).unwrap();
    let copy = bin.join("git");
    let real = String::from_utf8(real.stdout).unwrap();
    assert!(
        Command::new("cp")
            .arg(real.trim())
            .arg(&copy)
            .status()
            .unwrap()
            .success()
    );
    Command::new(&copy)
        .args(["-c", "import threading"])
        .status()
        .is_ok_and(|status| status.success())
        .then_some(copy)
}

#[test]
fn commit_clear_unowned_lock_passes_over_a_batch_reader_of_one_thread_only() {
    let s = store("veto-reader-threads");
    let Some(program) = python_named_git(&s) else {
        eprintln!("skipping: needs a python3 that runs from a copy");
        return;
    };
    // `cat-file` is the script python takes from the command line.
    std::fs::write(s.root.join("cat-file"), THREADED_READER).unwrap();
    let start = |two: bool| {
        for flag in ["two", "grow", "shrink"] {
            let _ = std::fs::remove_file(s.home.join(flag));
        }
        if two {
            std::fs::write(s.home.join("two"), "").unwrap();
        }
        let mut reader = Running(
            plain(&s, &program, &["cat-file", "--batch"])
                .spawn()
                .unwrap(),
        );
        let mut line = String::new();
        BufReader::new(reader.0.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line, "ready\n");
        assert_eq!(stat_field(reader.0.id(), 20), if two { "2" } else { "1" });
        reader
    };
    let request = unowned_lock_request(&s, LOCK, 31);
    let reader = start(true);
    refused(&s, &request, &[], "live_git_process", "two threads");
    drop(reader);
    let reader = start(false);
    cleared(&s, &request, "one thread");
    drop(reader);

    // Each count alone: the thread arrives, or leaves, between the two.
    for (two, change, after) in [(false, "grow", "2"), (true, "shrink", "1")] {
        let request = unowned_lock_request(&s, LOCK, 31);
        let reader = start(two);
        let pid = reader.0.id();
        let kept = Kept::of(&s);
        let pause = scan_pause(&s, "lock_proc_children_read", pid);
        let clear = pause.wait_for(s.spawn("commit-pending", &request, &[pause.env()]));
        std::fs::write(s.home.join(change), "").unwrap();
        until_true(change, || stat_field(pid, 20) == after);
        pause.release();
        let (code, out) = finish(clear);
        assert_eq!(code, 2, "{change}: {out}");
        assert_eq!(
            out["error"]["reason"], "live_git_process",
            "{change}: {out}"
        );
        kept.check(&s, change);
    }
}

/// `program` in a mount namespace of its own, in `cwd`, after `mount` has run
/// there with the store as `$1` and [`alias`] as `$2`.
fn mounted(s: &Store, mount: &str, cwd: &Path, program: &Path, args: &[&str]) -> Command {
    let script = format!(r#"{mount} && cd "$3" && shift 3 && exec "$@""#);
    let alias = alias(s);
    std::fs::create_dir_all(&alias).unwrap();
    let mut words: Vec<&Path> = vec![&s.root, &alias, cwd, program];
    words.extend(args.iter().map(Path::new));
    let mut command = namespace::command(&script, &words);
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", &s.home)
        .env("XDG_CONFIG_HOME", &s.home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    command
}

/// Where [`mounted`] puts the repository's other path.
fn alias(s: &Store) -> PathBuf {
    s.home.join("alias")
}

/// A git by its `argv[0]` that does nothing, so unlike a real one it stays in
/// the directory it is started in: a shell, waiting on its stdin.
fn idle(s: &Store) -> PathBuf {
    let program = s.home.join("idle/git");
    if !program.exists() {
        std::fs::create_dir(program.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink("/bin/sh", &program).unwrap();
    }
    program
}

const IDLE: [&str; 3] = ["-c", "echo ready; read line", "sh"];

/// `command`, an [`idle`] git, once it is running.
fn ready(mut command: Command) -> Running {
    let mut running = Running(command.spawn().unwrap());
    let mut line = String::new();
    BufReader::new(running.0.stdout.as_mut().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "ready\n");
    running
}

/// An [`idle`] git in `cwd`, with no mount.
fn standing(s: &Store, cwd: &Path) -> Running {
    let mut command = plain(s, &idle(s), &IDLE);
    command.current_dir(cwd);
    ready(command)
}

/// The same clear as [`refused`], by a Rivet that shares the mounts of `pid`.
/// From in there the gits outside, such as another test's, cannot be read, so
/// each one the scan names is passed over as if it had exited.
fn refused_within(s: &Store, request: &Value, pid: u32, case: &str) {
    let kept = Kept::of(s);
    let mut passed: Vec<String> = vec![];
    let out = loop {
        let (code, out) = clear_within(s, request, pid, &passed.join(","));
        assert_eq!(code, 2, "{case}, same mounts: {out}");
        kept.check(s, case);
        let message = out["error"]["message"].as_str().unwrap();
        let unread = message
            .strip_prefix("cannot inspect /proc for lock use: process ")
            .and_then(|rest| rest.strip_suffix(" cwd: Permission denied (os error 13)"))
            .filter(|other| *other != pid.to_string());
        let Some(other) = unread else { break out };
        passed.push(format!("lock_proc_cwd.{other}=ESRCH"));
        assert!(passed.len() < 200, "{case}, same mounts: {out}");
    };
    let message = out["error"]["message"].as_str().unwrap();
    assert!(
        message.contains(&format!("git process {pid} ")),
        "{case}, same mounts: {out}"
    );
}

fn clear_within(s: &Store, request: &Value, pid: u32, faults: &str) -> (i32, Value) {
    let mut command = Command::new("nsenter");
    without_debug_hooks(&mut command)
        .args(["-t", &pid.to_string(), "-U", "-m", "--preserve-credentials"])
        .args([env!("CARGO_BIN_EXE_markrivet"), "commit-pending", "--root"])
        .arg(&s.root)
        .envs(s.vars(&[]))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !faults.is_empty() {
        command.env("RIVET_TEST_FAULT", faults);
    }
    let mut child = command.spawn().unwrap();
    send_request(&mut child, request.to_string().as_bytes());
    finish(child)
}

const WHOLE: &str = r#"mount --bind "$1" "$2""#;
const GIT_DIR_ONLY: &str = r#"mount --bind "$1/.git" "$2""#;

#[test]
fn commit_clear_unowned_lock_vetoes_a_git_working_through_a_bind_mount() {
    let s = store("veto-mount");
    if !namespace::binds(&s.root) {
        return;
    }
    let request = unowned_lock_request(&s, LOCK, 31);
    let alias = alias(&s);
    let writer = Writer::prepare(
        mounted(
            &s,
            WHOLE,
            &alias,
            Path::new("git"),
            &["update-ref", "--stdin"],
        ),
        "mounted",
        &s.head(),
    );
    let pid = writer.0.id();
    let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).unwrap();
    assert_eq!(cwd, alias);
    let out = refused(&s, &request, &[], "live_git_process", "writer");
    let message = out["error"]["message"].as_str().unwrap();
    assert!(message.contains(&format!("git process {pid} ")), "{out}");
    refused_within(&s, &request, pid, "writer");
    writer.finish();

    // A directory mounted on its own child is its own parent by inode.
    std::fs::create_dir(s.root.join("tracking/again")).unwrap();
    let onto_child = r#"mount --bind "$1/tracking" "$1/tracking/again""#;
    for (case, mount, cwd) in [
        ("below the root", WHOLE, alias.join("tracking")),
        ("its .git alone", GIT_DIR_ONLY, alias.clone()),
        ("below its .git", GIT_DIR_ONLY, alias.join("refs/heads")),
        ("onto a child", onto_child, s.root.join("tracking/again")),
    ] {
        let git = ready(mounted(&s, mount, &cwd, &idle(&s), &IDLE));
        refused(&s, &request, &[], "live_git_process", case);
        refused_within(&s, &request, git.0.id(), case);
    }
    cleared(&s, &request, "all gone");
}

#[test]
fn commit_clear_unowned_lock_vetoes_a_git_naming_a_bind_mount() {
    let s = store("veto-mount-named");
    if !namespace::binds(&s.root) {
        return;
    }
    let request = unowned_lock_request(&s, LOCK, 31);
    let alias = alias(&s);
    let shown = alias.display().to_string();
    let page = alias.join(WIDGETS).display().to_string();
    let git_dir = format!("--git-dir={shown}/.git");
    let named: [(&str, &str, &[&str], Option<&Path>); 6] = [
        ("-C", WHOLE, &["-C", &shown], None),
        ("--git-dir=", WHOLE, &[&git_dir], None),
        ("relative", WHOLE, &["--work-tree", "alias"], None),
        ("a page", WHOLE, &["log", "--", &page], None),
        ("GIT_DIR", WHOLE, &[], Some(&alias)),
        (".git alone", GIT_DIR_ONLY, &["--git-dir", &shown], None),
    ];
    for (case, mount, args, variable) in named {
        let args = [&IDLE[..], args].concat();
        let mut command = mounted(&s, mount, &s.home, &idle(&s), &args);
        command.envs(variable.map(|value| ("GIT_DIR", value)));
        let git = ready(command);
        refused(&s, &request, &[], "live_git_process", case);
        refused_within(&s, &request, git.0.id(), case);
    }
    cleared(&s, &request, "all gone");
}

/// An [`idle`] git in `cwd` below a root directory of its own, where every path is
/// what it is outside. To the kernel each lies below [`alias`].
fn chrooted(s: &Store, cwd: &Path, args: &[&str]) -> Running {
    let (alias, cwd, idle) = (alias(s), cwd.display().to_string(), idle(s));
    let root = alias.display().to_string();
    let enter = r#"cd "$1" && shift && exec "$@""#;
    let words = [&root, "sh", "-c", enter, "sh", &cwd, idle.to_str().unwrap()];
    let words = [&words[..], &IDLE, args].concat();
    let all = r#"mount --rbind / "$2""#;
    let git = ready(mounted(s, all, Path::new("/"), Path::new("chroot"), &words));
    let seen = std::fs::read_link(format!("/proc/{}/root", git.0.id())).unwrap();
    assert_eq!(seen, alias);
    git
}

#[test]
fn commit_clear_unowned_lock_places_a_git_with_a_root_of_its_own() {
    let s = store("veto-chroot");
    if !namespace::binds(&s.root) {
        return;
    }
    let request = unowned_lock_request(&s, LOCK, 31);
    let page = s.root.join(WIDGETS).display().to_string();
    let git_dir = format!("--git-dir={}", s.root.join(".git").display());
    for (case, cwd, args) in [
        ("working there", s.root.join("tracking"), &[][..]),
        ("naming it", s.home.clone(), &[git_dir.as_str()]),
        ("naming a page", s.home.clone(), &["log", "--", &page]),
    ] {
        let git = chrooted(&s, &cwd, args);
        refused(&s, &request, &[], "live_git_process", case);
        refused_within(&s, &request, git.0.id(), case);
    }

    // Below a directory it may not search, which its root can still place.
    for (dir, inside) in [(s.root.join("shut"), true), (s.home.join("shut"), false)] {
        std::fs::create_dir_all(dir.join("deep")).unwrap();
        let _git = chrooted(&s, &dir.join("deep"), &[]);
        let _shut = Shut::new(dir);
        if inside {
            refused(&s, &request, &[], "live_git_process", "shut, there");
        } else {
            cleared(&s, &request, "shut, elsewhere");
        }
    }
}

#[test]
fn commit_clear_unowned_lock_passes_a_git_in_a_deleted_mounted_directory() {
    let s = store("veto-detached");
    if !namespace::binds(&s.root) {
        return;
    }
    let (alias, idle) = (alias(&s).display().to_string(), idle(&s));
    // Once detached it is its own parent, and not shown as the top.
    let gone = r#"mkdir "$1.gone" && mount --bind "$1.gone" "$1" && cd "$1" && rmdir "$1.gone""#;
    let detached = format!(r#"{gone} && umount -l "$1""#);
    let named_so = r#"mkdir "$1.src" "$1 (deleted)" && mount --bind "$1.src" "$1 (deleted)" &&
        cd "$1 (deleted)""#;
    for (case, prepare, shown) in [
        ("mounted", gone, format!("{alias} (deleted)")),
        ("detached", &detached, "/ (deleted)".to_string()),
        ("only named so", named_so, format!("{alias} (deleted)")),
    ] {
        let script = format!(r#"{prepare} && shift && exec "$@""#);
        let words = ["-c", &script, "sh", &alias, idle.to_str().unwrap()];
        let words = [&words[..], &IDLE].concat();
        let git = ready(mounted(&s, "true", Path::new("/"), Path::new("sh"), &words));
        let cwd = std::fs::read_link(format!("/proc/{}/cwd", git.0.id())).unwrap();
        assert_eq!(cwd, Path::new(&shown), "{case}");
        cleared(&s, &unowned_lock_request(&s, LOCK, 31), case);
    }
}

/// A repository in `<home>/<name>` that is not the store's.
fn unrelated(s: &Store, name: &str) -> PathBuf {
    let other = s.home.join(name);
    std::fs::create_dir_all(&other).unwrap();
    let out = git_command(&other, &s.home, &["init", "-q"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    other
}

#[test]
fn commit_clear_unowned_lock_passes_a_git_in_another_mounted_repository() {
    let s = store("veto-mount-other");
    if !namespace::binds(&s.root) {
        return;
    }
    let other = unrelated(&s, "other").display().to_string();
    let beside = format!(r#"mount --bind "{other}" "$2""#);
    // Its path there is this repository's path here.
    let over = format!(r#"mount --bind "{other}" "$1""#);
    let git_dir = s.root.join(".git").display().to_string();
    for (case, mount, cwd, args) in [
        ("beside", &beside, alias(&s), &[][..]),
        ("over", &over, s.root.clone(), &[]),
        ("named", &over, s.home.clone(), &["--git-dir", &git_dir]),
    ] {
        let args = [&IDLE[..], args].concat();
        let _git = ready(mounted(&s, mount, &cwd, &idle(&s), &args));
        cleared(&s, &unowned_lock_request(&s, LOCK, 31), case);
    }
}

#[test]
fn commit_clear_unowned_lock_places_a_git_below_a_directory_it_may_not_search() {
    let s = store("veto-unsearchable");
    let request = unowned_lock_request(&s, LOCK, 31);
    let inner = s.root.join("outer/inner");
    std::fs::create_dir_all(&inner).unwrap();
    let git = standing(&s, &inner);
    let shut = Shut::new(s.root.join("outer"));
    if std::fs::metadata(&inner).is_ok() {
        eprintln!("skipped: this user may search any directory");
        return;
    }
    refused(&s, &request, &[], "live_git_process", "in the repository");
    drop((git, shut));

    // Everything above the one directory in the way is seen by its path. With
    // two, no git lock can be cleared: `lock_veto_threads` has that case.
    let other = unrelated(&s, "outer/inner/other");
    let git = standing(&s, &other);
    let outer = Shut::new(s.home.join("outer"));
    cleared(&s, &request, "elsewhere");
    drop((outer, git));
}

#[test]
fn commit_clear_unowned_lock_vetoes_a_git_whose_repository_is_replaced_under_the_scan() {
    let s = store("veto-replaced-root");
    let request = unowned_lock_request(&s, LOCK, 31);
    // Its parent is the root, and `..` does not lead there.
    let shut = s.root.join("shut");
    std::fs::create_dir(&shut).unwrap();
    let git = standing(&s, &shut);
    let shut = Shut::new(shut);
    if std::fs::metadata(shut.0.join(".")).is_ok() {
        eprintln!("skipped: this user may search any directory");
        return;
    }
    let kept = Kept::of(&s);
    let pause = scan_pause(&s, "lock_proc_above_held", git.0.id());
    let clear = pause.wait_for(s.spawn("commit-pending", &request, &[pause.env()]));
    let aside = s.home.join("aside");
    std::fs::rename(&s.root, &aside).unwrap();
    std::fs::create_dir(&s.root).unwrap();
    pause.release();
    let (code, out) = finish(clear);
    std::fs::remove_dir(&s.root).unwrap();
    std::fs::rename(&aside, &s.root).unwrap();
    assert_eq!(code, 2, "{out}");
    assert_eq!(out["error"]["reason"], "live_git_process", "{out}");
    kept.check(&s, "replaced");
    drop((shut, git));
    cleared(&s, &request, "git gone");
}

/// The clear is refused as `process_unknown`, naming what of `pid` could not be
/// read and why, though `meanwhile` ran while the scan was paused at `point`
/// for it. `after` puts back what the checks need.
fn unplaced_by(
    s: &Store,
    request: &Value,
    (point, pid, what): (&str, u32, &str),
    meanwhile: impl FnOnce(),
    after: impl FnOnce(),
) {
    let kept = Kept::of(s);
    let pause = scan_pause(s, point, pid);
    let clear = pause.wait_for(s.spawn("commit-pending", request, &[pause.env()]));
    meanwhile();
    pause.release();
    let (code, out) = finish(clear);
    after();
    assert_eq!(code, 2, "{point} {what}: {out}");
    let error = &out["error"];
    assert_eq!(error["reason"], "process_unknown", "{point} {what}: {out}");
    let message = error["message"].as_str().unwrap();
    let named = format!("process {pid} {what}: ");
    assert!(message.contains(&named), "{point} {what}: {out}");
    kept.check(s, what);
}

#[test]
fn commit_clear_unowned_lock_keeps_a_lock_when_a_git_is_moved_during_the_walk() {
    let s = store("veto-moved");
    let request = unowned_lock_request(&s, LOCK, 31);
    let mv = |from: PathBuf, to: PathBuf| std::fs::rename(from, to).unwrap();
    // The walk has reached `a`, which then leaves the repository without `x`.
    std::fs::create_dir_all(s.root.join("a/x")).unwrap();
    std::fs::create_dir(s.root.join("z")).unwrap();
    let git = standing(&s, &s.root.join("a/x"));
    unplaced_by(
        &s,
        &request,
        ("lock_proc_climbed", git.0.id(), "cwd"),
        || {
            mv(s.root.join("a/x"), s.root.join("z/x"));
            mv(s.root.join("a"), s.home.join("a"));
        },
        || {},
    );
    refused(&s, &request, &[], "live_git_process", "a retry");
    drop(git);

    // One that never was in the repository refuses that clear and no other.
    std::fs::create_dir_all(s.home.join("b/x")).unwrap();
    let git = standing(&s, &s.home.join("b/x"));
    unplaced_by(
        &s,
        &request,
        ("lock_proc_climbed", git.0.id(), "cwd"),
        || mv(s.home.join("b/x"), s.home.join("x")),
        || {},
    );
    cleared(&s, &request, "a retry, elsewhere");
    let request = unowned_lock_request(&s, LOCK, 31);
    let pause = scan_pause(&s, "lock_proc_climbed", git.0.id());
    let clear = pause.wait_for(s.spawn("commit-pending", &request, &[pause.env()]));
    pause.release();
    let (code, out) = finish(clear);
    assert_eq!(code, 0, "nobody moved it: {out}");
    assert_eq!(out["cleared"], LOCK, "nobody moved it: {out}");
}

#[test]
fn commit_clear_unowned_lock_keeps_a_lock_when_a_symlink_takes_a_gits_place() {
    let s = store("veto-symlinked-back");
    let request = unowned_lock_request(&s, LOCK, 31);
    let aside = s.home.join("aside");
    let replace = |name: &str| {
        std::fs::rename(&s.root, &aside).unwrap();
        std::fs::create_dir(&s.root).unwrap();
        std::os::unix::fs::symlink(aside.join(name), s.root.join(name)).unwrap();
    };
    let restore = || {
        std::fs::remove_dir_all(&s.root).unwrap();
        std::fs::rename(&aside, &s.root).unwrap();
    };
    // A file has no `..`, so its parent is found by path.
    let git = named_git(&s, &[], &[("GIT_DIR", &s.root.join("notes.txt"))]);
    refused(&s, &request, &[], "live_git_process", "a file, still");
    unplaced_by(
        &s,
        &request,
        ("lock_proc_above_read", git.0.id(), "path"),
        || replace("notes.txt"),
        restore,
    );
    // So is that of a file whose directory is gone when it is looked for.
    unplaced_by(
        &s,
        &request,
        ("lock_proc_above_read", git.0.id(), "path"),
        || std::fs::rename(&s.root, &aside).unwrap(),
        || std::fs::rename(&aside, &s.root).unwrap(),
    );
    drop(git);

    let shut = s.root.join("shut");
    std::fs::create_dir(&shut).unwrap();
    let git = standing(&s, &shut);
    let shut = Shut::new(shut);
    if std::fs::metadata(shut.0.join(".")).is_ok() {
        eprintln!("skipped: this user may search any directory");
        return;
    }
    unplaced_by(
        &s,
        &request,
        ("lock_proc_above_read", git.0.id(), "cwd"),
        || replace("shut"),
        restore,
    );
    drop((shut, git));
    cleared(&s, &request, "git gone");
}

#[test]
fn commit_clear_unowned_lock_places_a_git_whose_directory_was_deleted() {
    let s = store("veto-deleted-cwd");
    let request = unowned_lock_request(&s, LOCK, 31);
    for (dir, inside) in [
        (s.root.join("gone/deep"), true),
        (s.home.join("gone"), false),
    ] {
        std::fs::create_dir_all(&dir).unwrap();
        let _git = standing(&s, &dir);
        std::fs::remove_dir_all(&dir).unwrap();
        if inside {
            refused(&s, &request, &[], "live_git_process", "in the repository");
        } else {
            cleared(&s, &request, "elsewhere");
        }
    }
}
