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
    let s = Store::new("veto-readers", "refuse");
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
    let s = Store::new("veto-lookalikes", "refuse");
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
    let s = Store::new("veto-reader-plus", "refuse");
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
    let s = Store::new("veto-hook", "refuse");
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
    let s = Store::new("veto-hook-worker", "refuse");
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
    let s = Store::new("veto-sigchld", "refuse");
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
    let s = Store::new("veto-unreadable", "refuse");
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
    let s = Store::new("veto-uninspectable", "refuse");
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
    let s = Store::new("veto-replaced-writer", "refuse");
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
    let s = Store::new("veto-replaced-reader", "refuse");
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
