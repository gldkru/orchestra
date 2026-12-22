//! A project driven the way agents drive it: `orchestra run` that returns
//! when somebody is needed, reports from git worktrees, git checks. Real
//! binary, real git, adapters replaced by one-liners.

use serde_json::{Value, json};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_orchestra");
const POLICY: &str = r#"
[[pools]]
name = "work"
max_sessions = 2
max_active = 2
[[profiles]]
name = "w"
pool = "work"
provider = "models"
[routing]
default = "w"
[runtime]
poll_millis = 20
[handles.remove_workspace]
cmd = ["true"]
[handles.start_session]
cmd = ["echo", "term"]
[handles.send_message]
cmd = ["true"]
[handles.stop_session]
cmd = ["true"]
[handles.create_workspace]
cmd = ["sh", "-c", "b=$(jq -r .branch); git worktree add -q -b $b wt/$b 2>/dev/null; echo $PWD/wt/$b"]
"#;

struct Project(tempfile::TempDir);

impl Project {
    /// A git project with one S task whose worker runs in its own worktree.
    fn new(extra: &str) -> Self {
        Self::with("", extra)
    }

    /// The same with more task fields.
    fn with(task: &str, extra: &str) -> Self {
        let p = Project(tempfile::tempdir().unwrap());
        p.git(p.dir(), &["init", "-q", "-b", "main"]);
        std::fs::write(p.dir().join("a"), "1\n").unwrap();
        std::fs::write(p.dir().join(".gitignore"), "wt/\n").unwrap();
        p.git(p.dir(), &["add", "."]);
        p.git(p.dir(), &["commit", "-qm", "init"]);
        ok(p.orchestra(p.dir(), &["init"]));
        p.config(extra);
        std::fs::write(p.dir().join(".orchestra/tasks/t.toml"), format!("[[tasks]]\nkey = \"a\"\ntier = \"S\"\n{task}")).unwrap();
        ok(p.orchestra(p.dir(), &["add", ".orchestra/tasks/t.toml"]));
        p.settle("Running");
        p
    }

    /// Run the effects that are due; the task then is in `phase`.
    fn settle(&self, phase: &str) {
        for _ in 0..3 {
            ok(self.orchestra(self.dir(), &["run", "--once"]));
        }
        assert_eq!(self.status()["tasks"][0]["phase"], phase);
    }

    fn dir(&self) -> &Path {
        self.0.path()
    }

    fn config(&self, extra: &str) {
        std::fs::write(self.dir().join(".orchestra/orchestra.toml"), format!("{POLICY}{extra}")).unwrap();
    }

    fn worktree(&self) -> PathBuf {
        self.dir().join("wt/task/a")
    }

    fn command(&self, cwd: &Path, args: &[&str]) -> Command {
        let mut c = Command::new(BIN);
        c.args(args).current_dir(cwd).env_remove("ORCHESTRA_CONFIG").env_remove("ORCHESTRA_SESSION");
        c
    }

    fn orchestra(&self, cwd: &Path, args: &[&str]) -> Output {
        self.command(cwd, args).output().unwrap()
    }

    fn git(&self, cwd: &Path, args: &[&str]) -> String {
        let id = ["-c", "user.name=t", "-c", "user.email=t@t"];
        let o = Command::new("git").args(id).args(args).current_dir(cwd).output().unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap().trim().to_string()
    }

    fn status(&self) -> Value {
        serde_json::from_slice(&ok(self.orchestra(self.dir(), &["--json", "status"])).stdout).unwrap()
    }

    /// The worker reports `head` from its worktree; the refusal, if any.
    fn done(&self, head: &str) -> Result<(), String> {
        self.done_with(head, &[])
    }

    fn done_with(&self, head: &str, more: &[&str]) -> Result<(), String> {
        let session = self.status()["tasks"][0]["worker"].to_string();
        let args = ["report", "--session", &session, "done", "--branch", "task/a", "--head", head];
        let o = self.orchestra(&self.worktree(), &[&args, more].concat());
        if o.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&o.stderr).into_owned()) }
    }

    fn commit(&self, text: &str) -> String {
        std::fs::write(self.worktree().join("a"), text).unwrap();
        self.git(&self.worktree(), &["commit", "-qam", "work"]);
        self.git(&self.worktree(), &["rev-parse", "HEAD"])
    }
}

fn ok(o: Output) -> Output {
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    o
}

fn text(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

struct Running(Child);

impl Running {
    fn finish(mut self) -> String {
        let start = Instant::now();
        while self.0.try_wait().unwrap().is_none() {
            assert!(start.elapsed() < Duration::from_secs(20), "run did not return");
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut out = String::new();
        std::io::Read::read_to_string(&mut self.0.stdout.take().unwrap(), &mut out).unwrap();
        out
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `run` in the background, past reading its config.
fn start(p: &Project) -> Running {
    start_from(p, Path::new(BIN))
}

fn start_from(p: &Project, bin: &Path) -> Running {
    let lock = p.dir().join(".orchestra/state.run");
    let _ = std::fs::remove_file(&lock);
    let mut command = Command::new(bin);
    command.arg("run").current_dir(p.dir()).env_remove("ORCHESTRA_CONFIG").env_remove("ORCHESTRA_SESSION");
    let run = Running(command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap());
    // Its pid is there once it holds the lock.
    until("run did not start", || std::fs::read_to_string(&lock).is_ok_and(|pid| pid == run.0.id().to_string()));
    run
}

fn until(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn run_returns_for_a_question_and_not_twice_for_the_same_one() {
    let p = Project::new("");
    let run = start(&p);
    std::thread::sleep(Duration::from_millis(50));
    let second = p.orchestra(p.dir(), &["run"]);
    assert!(!second.status.success(), "one run per project");
    // Asked from the worktree: it has no `.orchestra` of its own.
    let session = p.status()["tasks"][0]["worker"].to_string();
    ok(p.orchestra(&p.worktree(), &["report", "--session", &session, "ask", "which", "port?"]));
    let out = run.finish();
    assert!(out.contains("which port?") && out.contains("orchestra answer a"), "{out}");

    // A second task works on while the question stays open for a person.
    std::fs::write(p.dir().join("b.toml"), "[[tasks]]\nkey = \"b\"\ntier = \"S\"\n").unwrap();
    ok(p.orchestra(p.dir(), &["add", "b.toml"]));
    let mut run = start(&p);
    std::thread::sleep(Duration::from_millis(500));
    assert!(run.0.try_wait().unwrap().is_none(), "the open question was reported already");
    // SAFETY: our own child.
    unsafe { libc::kill(run.0.id() as i32, libc::SIGTERM) };
    run.finish();
}

#[test]
fn run_returns_when_everything_is_settled() {
    let p = Project::new("");
    ok(p.orchestra(p.dir(), &["cancel", "a"]));
    assert!(start(&p).finish().contains("all tasks settled"));
}

#[test]
fn a_report_must_match_the_repository() {
    let p = Project::new("[repo]\n");
    let main = p.git(p.dir(), &["rev-parse", "main"]);
    assert!(p.done(&main).unwrap_err().contains("adds nothing"));
    assert!(p.done("deadbeef").unwrap_err().contains("not in the repository"));
    let old = p.commit("2\n");
    let head = p.commit("1\n2\n3\n");
    assert!(p.done(&old).unwrap_err().contains("is at"));
    std::fs::write(p.worktree().join("forgotten"), "").unwrap();
    assert!(p.done(&head).unwrap_err().contains("forgotten"));
    assert_eq!(p.status()["tasks"][0]["phase"], "Running", "refusals stay with the worker");
    std::fs::remove_file(p.worktree().join("forgotten")).unwrap();
    p.done(&head[..9]).unwrap();
    assert_eq!(p.status()["tasks"][0]["head"], json!(head), "the engine gets the full SHA");
}

#[test]
fn an_approval_survives_a_clean_rebase_and_nothing_else() {
    let p = Project::with("human_gate = true\n", "[handles.enqueue]\ncmd = [\"true\"]\n[repo]\n");
    let ws = p.worktree();
    p.done(&p.commit("work\n")).unwrap();
    assert_eq!(p.status()["tasks"][0]["phase"], "AwaitingHuman");
    ok(p.orchestra(p.dir(), &["approve", "a"]));

    let rejected = |head: &str| {
        ok(p.orchestra(p.dir(), &["queue", "rejected", "--branch", "task/a", "--head", head, "--conflict", "b"]));
        p.settle("Running");
    };
    let head = || p.git(&ws, &["rev-parse", "HEAD"]);
    // A short head is the same head.
    rejected(&head()[..9]);
    std::fs::write(p.dir().join("b"), "").unwrap();
    p.git(p.dir(), &["add", "b"]);
    p.git(p.dir(), &["commit", "-qm", "main moves"]);
    let before = head();
    p.git(&ws, &["rebase", "-q", "main"]);
    assert_ne!(before, head());
    p.done(&head()).unwrap();
    assert_eq!(p.status()["tasks"][0]["phase"], "Enqueued");

    rejected(&head());
    p.done(&p.commit("other work\n")).unwrap();
    assert_eq!(p.status()["tasks"][0]["phase"], "AwaitingHuman");
}

#[test]
fn a_renumber_may_change_the_number_only() {
    for (body, phase) in [("-- step 1\n", "AwaitingHuman"), ("-- step\n", "Enqueued")] {
        let lane = "[[lanes]]\nname = \"migration\"\nnext = 10\n[handles.enqueue]\ncmd = [\"true\"]\n[repo]\n";
        let p = Project::with("human_gate = true\nlanes = [\"migration\"]\n", lane);
        let ws = p.worktree();
        std::fs::write(ws.join("0009_x.sql"), body).unwrap();
        p.git(&ws, &["add", "."]);
        p.git(&ws, &["commit", "-qm", "work"]);
        p.done_with(&p.git(&ws, &["rev-parse", "HEAD"]), &["--ordinal", "migration=9"]).unwrap();
        ok(p.orchestra(p.dir(), &["approve", "a"]));
        p.settle("Running");
        p.git(&ws, &["mv", "0009_x.sql", "0010_x.sql"]);
        if phase == "AwaitingHuman" {
            std::fs::write(ws.join("0010_x.sql"), "-- step 2\n").unwrap();
        }
        p.git(&ws, &["commit", "-qam", "renumber"]);
        p.done_with(&p.git(&ws, &["rev-parse", "HEAD"]), &["--ordinal", "migration=10"]).unwrap();
        assert_eq!(p.status()["tasks"][0]["phase"], phase);
    }
}

#[test]
fn an_approved_commit_reaches_the_queue_repository() {
    let queue = tempfile::tempdir().unwrap();
    let url = queue.path().to_str().unwrap();
    let handle = "[handles.enqueue]\ncmd = [\"true\"]\n";
    let p = Project::new(&format!("{handle}[repo]\npublish = {url:?}\n"));
    p.git(queue.path(), &["init", "-q", "--bare"]);
    // An earlier, since rewritten attempt is still there.
    let old = p.commit("old\n");
    p.git(p.dir(), &["push", "-q", url, "task/a"]);
    p.git(&p.worktree(), &["reset", "-q", "--hard", "main"]);
    let head = p.commit("new\n");
    assert_ne!(old, head);
    p.done(&head).unwrap();
    ok(p.orchestra(p.dir(), &["run", "--once"]));
    assert_eq!(p.git(queue.path(), &["rev-parse", "task/a"]), head);
}

#[test]
fn a_poll_reports_to_the_project_that_ran_it() {
    let event = r#"echo '{"type":"main_flake","test":"e2e::login"}' | "$ORCHESTRA_BIN" event"#;
    let p = Project::new(&format!("[[polls]]\ncmd = [\"sh\", \"-c\", {event:?}]\n"));
    let out = start(&p).finish();
    assert!(out.contains("e2e::login") && out.contains("dismiss"), "{out}");
}

#[test]
fn a_config_edit_applies_to_a_running_run_and_a_broken_one_does_not() {
    let p = Project::new("");
    let mut run = start(&p);
    // Kept open: `run` must not lose its stderr.
    let mut log = std::io::BufReader::new(run.0.stderr.take().unwrap()).lines();
    p.config("[[pools]");
    assert!(log.any(|l| l.unwrap().contains("keeping the running config")));
    p.config("[[polls]]\ncmd = [\"touch\", \"edited\"]\n");
    let start = Instant::now();
    while !p.dir().join("edited").exists() {
        assert!(start.elapsed() < Duration::from_secs(20), "the edit never applied");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_report_between_an_edit_and_the_reload_is_decided_by_the_running_policy() {
    // The poll keeps `run` inside one round, so it cannot reload yet.
    let base = "[handles.enqueue]\ncmd = [\"true\"]\n[[polls]]\ncmd = [\"sh\", \"-c\", \"touch polling; while [ ! -e go ]; do sleep 0.02; done\"]\n";
    let p = Project::new("[handles.enqueue]\ncmd = [\"true\"]\n");
    p.config(base);
    let mut run = start(&p);
    let mut log = std::io::BufReader::new(run.0.stderr.take().unwrap()).lines();
    let since = Instant::now();
    while !p.dir().join("polling").exists() {
        assert!(since.elapsed() < Duration::from_secs(20), "the poll never started");
        std::thread::sleep(Duration::from_millis(5));
    }
    // Under the new policy this report, without evidence, is not enough.
    p.config(&format!("{base}[engine]\nevidence_tiers = [\"S\"]\n"));
    p.done(&p.commit("work\n")).unwrap();
    assert_eq!(p.status()["tasks"][0]["phase"], "Enqueued");
    // `run` itself still switches, once it gets to read the edit.
    std::fs::write(p.dir().join("go"), "").unwrap();
    assert!(log.any(|l| l.unwrap().contains("policy changed")));
}

#[test]
fn without_a_run_a_command_switches_the_policy_and_a_read_does_not() {
    let p = Project::new("");
    // The lock file of a finished `run` stays behind.
    assert!(p.dir().join(".orchestra/state.run").exists());
    p.config("[review]\nS = \"w\"\n");
    for read in ["status", "board", "stats", "effects"] {
        let o = ok(p.orchestra(p.dir(), &[read]));
        assert!(!String::from_utf8_lossy(&o.stderr).contains("policy changed"), "{read}");
    }
    let tick = ok(p.orchestra(p.dir(), &["tick"]));
    assert!(String::from_utf8_lossy(&tick.stderr).contains("policy changed"), "reads recorded nothing before");
    p.done(&p.commit("work\n")).unwrap();
    assert_eq!(p.status()["tasks"][0]["phase"], "InReview");
}

/// An installed copy of the binary, replaced the way an upgrade does it.
struct Installed(PathBuf);

impl Installed {
    fn new(p: &Project) -> Self {
        let bin = Installed(p.dir().join(".orchestra/orchestra"));
        bin.replace(None);
        bin
    }

    /// Put `script`, or another copy of the real binary, in its place. `cp`
    /// writes it: a file this process has open for writing cannot be executed.
    fn replace(&self, script: Option<&str>) {
        let (next, source) = (self.0.with_extension("next"), self.0.with_extension("sh"));
        if let Some(body) = script {
            std::fs::write(&source, format!("#!/bin/sh\n{body}\n")).unwrap();
        }
        let from = if script.is_some() { source.as_path() } else { Path::new(BIN) };
        ok(Command::new("cp").args([from, &next]).output().unwrap());
        ok(Command::new("chmod").arg("+x").arg(&next).output().unwrap());
        std::fs::rename(next, &self.0).unwrap();
    }
}

type Log = std::io::Lines<std::io::BufReader<std::process::ChildStderr>>;

fn log(run: &mut Running) -> Log {
    std::io::BufReader::new(run.0.stderr.take().unwrap()).lines()
}

fn wait_for(log: &mut Log, text: &str) {
    let mut seen = Vec::new();
    for line in log {
        let line = line.unwrap();
        if line.contains(text) {
            return;
        }
        seen.push(line);
    }
    panic!("run ended without {text:?}: {seen:#?}");
}

/// The database now belongs to a version from the future.
fn raise_format(p: &Project) {
    let db = rusqlite::Connection::open(p.dir().join(".orchestra/state.db")).unwrap();
    db.busy_timeout(Duration::from_secs(20)).unwrap();
    for (key, value) in [("format", "999"), ("format_version", "9.9.9")] {
        assert_eq!(db.execute("UPDATE meta SET value = ?2 WHERE key = ?1", [key, value]).unwrap(), 1);
    }
}

fn stop(run: &Running) {
    // SAFETY: our own child.
    unsafe { libc::kill(run.0.id() as i32, libc::SIGTERM) };
}

const QUEUE: &str = "[handles.enqueue]\ncmd = [\"true\"]\n";

#[test]
fn run_goes_on_as_the_new_binary_while_a_session_works() {
    let p = Project::new(&format!("{QUEUE}[[polls]]\ncmd = [\"touch\", \"round\"]\nevery_secs = 0\n"));
    let round = p.dir().join("round");
    let bin = Installed::new(&p);
    let mut run = start_from(&p, &bin.0);
    let mut log = log(&mut run);
    let path = p.dir().join(".orchestra/state.run");
    let over = std::sync::atomic::AtomicBool::new(false);
    let relaxed = std::sync::atomic::Ordering::Relaxed;
    std::thread::scope(|scope| {
        let watch = scope.spawn(|| {
            let (mut free, mut looks) = (0, 0);
            while !over.load(relaxed) {
                let file = std::fs::File::open(&path).unwrap();
                free += file.try_lock_shared().is_ok() as u32;
                looks += 1;
            }
            (free, looks)
        });
        for _ in 0..2 {
            bin.replace(None);
            wait_for(&mut log, "upgrading `run`: orchestra ");
            // The old one says so after its last round, so whoever touches
            // the file again is the new one, which then follows its own file.
            std::fs::remove_file(&round).unwrap();
            until("the new one is not at work", || round.exists());
        }
        p.done(&p.commit("work\n")).unwrap();
        until("the hand-over never ran", || {
            let o = ok(p.orchestra(p.dir(), &["effects", "--all"]));
            text(&o).lines().any(|l| l.contains(" enqueue ") && l.contains(" done "))
        });
        over.store(true, relaxed);
        let (free, looks) = watch.join().unwrap();
        assert!(free == 0 && looks > 0, "the lock was free {free} of {looks} times");
    });
    assert_eq!(p.status()["tasks"][0]["phase"], "Enqueued", "the report counts");
    let head = p.git(&p.worktree(), &["rev-parse", "HEAD"]);
    ok(p.orchestra(p.dir(), &["queue", "landed", "--branch", "task/a", "--head", &head]));
    assert_eq!(run.finish(), "all tasks settled\n", "the same output, once");
    let effects = text(&ok(p.orchestra(p.dir(), &["effects", "--all"])));
    assert_eq!(effects.matches(" start_session ").count(), 1, "{effects}");
}

#[test]
fn a_broken_replacement_leaves_run_at_work() {
    let p = Project::new(QUEUE);
    let bin = Installed::new(&p);
    let mut run = start_from(&p, &bin.0);
    let mut log = log(&mut run);
    bin.replace(Some("echo no such thing >&2; exit 2"));
    wait_for(&mut log, "no such thing");
    bin.replace(Some("exit 0"));
    wait_for(&mut log, "does not accept");
    // Accepts, and then cannot be started.
    bin.replace(Some("chmod -x \"$0\"; echo orchestra 9.9.9"));
    wait_for(&mut log, "exec: Permission denied");
    // `run` still executes effects.
    p.done(&p.commit("work\n")).unwrap();
    until("the old one stopped working", || {
        text(&ok(p.orchestra(p.dir(), &["effects", "--all"]))).lines().any(|l| l.contains(" enqueue ") && l.contains(" done "))
    });
    // A good binary has to read the config, too, and gets another chance when
    // that is repaired.
    p.config("[[pools]");
    bin.replace(None);
    wait_for(&mut log, "does not accept");
    p.config(QUEUE);
    wait_for(&mut log, "upgrading");
    stop(&run);
    assert_eq!(run.finish(), "");
}

#[test]
fn a_stop_signal_wins_over_the_upgrade() {
    let p = Project::new("");
    let bin = Installed::new(&p);
    let mut run = start_from(&p, &bin.0);
    let mut log = log(&mut run);
    bin.replace(Some("case \"$*\" in *--accept*) kill -TERM $PPID; echo orchestra 9.9.9;; *) touch ran;; esac"));
    assert!(!log.any(|l| l.unwrap().contains("upgrading")));
    assert!(run.0.wait().unwrap().success());
    assert!(!p.dir().join("ran").exists());
}

#[test]
fn a_link_that_points_to_another_binary_is_a_replacement() {
    let p = Project::new("");
    let bin = Installed::new(&p);
    let link = |to: &Path| {
        let next = p.dir().join(".orchestra/link.next");
        std::os::unix::fs::symlink(to, &next).unwrap();
        std::fs::rename(next, p.dir().join(".orchestra/link")).unwrap();
    };
    link(&bin.0);
    let mut run = start_from(&p, &p.dir().join(".orchestra/link"));
    let mut log = log(&mut run);
    link(Path::new(BIN));
    wait_for(&mut log, "upgrading");
    stop(&run);
    run.finish();
}

#[test]
fn a_newer_database_is_refused_and_not_touched() {
    let p = Project::new("");
    let file = p.dir().join(".orchestra/state.db");
    raise_format(&p);
    let own = text(&ok(p.orchestra(p.dir(), &["--version"])));
    let own = format!("this one, {}, writes", own.trim().strip_prefix("orchestra ").unwrap());
    let before = std::fs::read(&file).unwrap();
    let commands: [&[&str]; 18] = [
        &["add", ".orchestra/tasks/t.toml"],
        &["adopt", ".orchestra/tasks/t.toml"],
        &["revise", "a", "x"],
        &["answer", "a", "x"],
        &["approve", "a"],
        &["resolve", "1", "retry"],
        &["cancel", "a"],
        &["hold", "h", "--reason", "x"],
        &["release", "h"],
        &["report", "--session", "1", "heartbeat"],
        &["queue", "flake", "x"],
        &["pressure", "work", "high"],
        &["rate-limited", "models", "9"],
        &["event"],
        &["ack", "1"],
        &["tick"],
        &["run"],
        &["run", "--once"],
    ];
    for args in commands {
        let o = p.orchestra(p.dir(), args);
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(!o.status.success() && err.contains("needs orchestra 9.9.9") && err.contains(&own), "{args:?}: {err}");
        assert!(std::fs::read(&file).unwrap() == before, "{args:?} wrote");
    }
}

/// An effect is under way when the new version takes the database over.
#[test]
fn a_result_the_old_version_cannot_record_goes_through_the_new_one() {
    let slow = "[handles.enqueue]\ncmd = [\"sh\", \"-c\", \"touch busy; while [ ! -e go ]; do sleep 0.02; done; echo ticket\"]\n";
    for replaced in [true, false] {
        let p = Project::new(slow);
        let bin = Installed::new(&p);
        let mut run = start_from(&p, &bin.0);
        let mut log = log(&mut run);
        p.done(&p.commit("work\n")).unwrap();
        until("no effect ran", || p.dir().join("busy").exists());
        raise_format(&p);
        // Not the bytes: closing the file moves what is in the WAL into it.
        let db = rusqlite::Connection::open(p.dir().join(".orchestra/state.db")).unwrap();
        let commits = || db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0)).unwrap();
        let before = commits();
        if replaced {
            bin.replace(Some("case \"$*\" in *--accept*) echo orchestra 9.9.9;; *) echo \"$$ $*\" >>calls;; esac"));
        }
        std::fs::write(p.dir().join("go"), "").unwrap();
        if replaced {
            wait_for(&mut log, "-> 9.9.9");
            let pid = run.0.id();
            run.finish();
            let calls = std::fs::read_to_string(p.dir().join("calls")).unwrap();
            let calls: Vec<&str> = calls.lines().collect();
            assert!(calls.len() == 2 && calls[0].contains(" ack ") && calls[0].ends_with("--handle=ticket"), "{calls:?}");
            assert_eq!(calls[1], format!("{pid} run"), "the same process, the same arguments");
        } else {
            let said: Vec<String> = log.map(Result::unwrap).collect();
            let said = said.join("\n");
            assert!(said.contains("needs orchestra 9.9.9") && said.contains("--handle=ticket"), "{said}");
            assert!(!run.0.wait().unwrap().success());
            assert_eq!(commits(), before, "the old version wrote");
        }
    }
}

/// `orchestra adapter orca` against a fake Orca that answers from files and
/// logs its calls.
struct Orca(tempfile::TempDir);

impl Orca {
    fn new() -> Self {
        let o = Orca(tempfile::tempdir().unwrap());
        let body = r#"#!/bin/sh
printf '%s\n' "$*" >>"$FAKE/calls"
cat "$FAKE/$1-$2.json"
"#;
        std::fs::write(o.path("orca"), body).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(o.path("orca"), std::fs::Permissions::from_mode(0o755)).unwrap();
        o
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn says(&self, command: &str, reply: Value) {
        std::fs::write(self.path(&format!("{command}.json")), reply.to_string()).unwrap();
    }

    fn effect(&self, p: &Project, effect: Value) -> Output {
        let file = self.path("effect.json");
        std::fs::write(&file, effect.to_string()).unwrap();
        self.command(p, &["adapter", "orca"])
            .env("ORCHESTRA_OP", effect["op"].as_str().unwrap())
            .env("ORCHESTRA_EFFECT_ID", effect["id"].to_string())
            .stdin(std::fs::File::open(file).unwrap())
            .output()
            .unwrap()
    }

    fn command(&self, p: &Project, args: &[&str]) -> Command {
        let mut c = p.command(p.dir(), args);
        c.env("ORCA_BIN", self.path("orca")).env("FAKE", self.0.path()).env("ORCHESTRA_BIN", BIN).env("ORCHESTRA_BASE_REF", "main");
        c.env("ORCHESTRA_CONFIG", p.dir().join(".orchestra/orchestra.toml"));
        c
    }

    fn calls(&self, prefix: &str) -> Vec<String> {
        let all = std::fs::read_to_string(self.path("calls")).unwrap_or_default();
        all.lines().filter(|l| l.starts_with(prefix)).map(String::from).collect()
    }
}

#[test]
fn a_repeated_launch_is_the_same_launch() {
    let (p, orca) = (Project::new(""), Orca::new());
    let effect = json!({"id": 7, "op": "start_session", "session": 3, "task": "a", "role": "Worker", "profile": "w", "pool": "work",
        "workspace": "/ws", "branch": "task/a", "brief": ["notes.md"], "message": null});
    std::fs::write(orca.path("agent-launch.json"), "connection reset").unwrap();
    assert_eq!(orca.effect(&p, effect.clone()).status.code(), Some(75));
    orca.says("agent-launch", json!({"ok": true, "result": {"outcome": {"handle": "term_1"}}}));
    // What the prompt is built from may change in between.
    std::fs::write(p.dir().join("notes.md"), "").unwrap();
    assert_eq!(text(&ok(orca.effect(&p, effect.clone()))).trim(), "term_1");
    // `orchestra run` died before it recorded the handle.
    assert_eq!(text(&ok(orca.effect(&p, effect))).trim(), "term_1");
    let calls = std::fs::read_to_string(orca.path("calls")).unwrap();
    let launches: Vec<&str> = calls.split("agent launch ").skip(1).collect();
    assert_eq!(launches.len(), 3);
    assert!(launches.iter().all(|l| *l == launches[0]), "same id, same prompt: {launches:?}");
}

#[test]
fn a_reviewer_never_gets_the_workers_workspace() {
    let (p, orca) = (Project::new(""), Orca::new());
    let worker = json!({"branch": "refs/heads/task/a", "path": "/ws/worker"});
    orca.says("worktree-list", json!({"ok": true, "result": {"worktrees": [worker]}}));
    orca.says("worktree-create", json!({"ok": true, "result": {"worktree": {"path": "/ws/review"}}}));
    let create = |role: &str| json!({"id": 9, "op": "create_workspace", "task": "a", "role": role, "branch": "task/a", "base": "abc"});
    assert_eq!(text(&ok(orca.effect(&p, create("Worker")))).trim(), "/ws/worker", "a retry finds the first attempt");
    assert_eq!(text(&ok(orca.effect(&p, create("Reviewer")))).trim(), "/ws/review");
    let calls = orca.calls("worktree create");
    assert!(calls.len() == 1 && calls[0].contains("--branch review/a-9 --base-branch abc"), "{calls:?}");
}

#[test]
fn a_closed_terminal_ends_the_session() {
    let (p, orca) = (Project::new(""), Orca::new());
    orca.says("agent-list", json!({"ok": true, "result": {"agents": []}}));
    let term = json!({"handle": "term", "tabId": "t", "leafId": "l"});
    orca.says("terminal-list", json!({"ok": true, "result": {"terminals": [term]}}));
    ok(orca.command(&p, &["adapter", "orca", "sync"]).output().unwrap());
    assert_eq!(p.status()["tasks"][0]["phase"], "Running");
    orca.says("terminal-list", json!({"ok": true, "result": {"terminals": []}}));
    ok(orca.command(&p, &["adapter", "orca", "sync"]).output().unwrap());
    assert_eq!(p.status()["tasks"][0]["attempt"], 1, "restarted instead of waiting for a stall");
}

#[test]
fn removing_a_workspace_keeps_uncommitted_work_on_the_branch() {
    let (p, orca) = (Project::new(""), Orca::new());
    orca.says("worktree-rm", json!({"ok": true, "result": {}}));
    p.git(p.dir(), &["config", "user.name", "t"]);
    p.git(p.dir(), &["config", "user.email", "t@t"]);
    std::fs::write(p.worktree().join("draft"), "").unwrap();
    ok(orca.effect(&p, json!({"id": 5, "op": "remove_workspace", "task": "a", "workspace": p.worktree()})));
    assert_eq!(p.git(p.dir(), &["show", "--format=%s", "--name-only", "task/a"]), "wip: checkpoint\n\ndraft");
}

#[test]
fn the_project_check_refuses_a_report_before_the_engine_sees_it() {
    let p = Project::new("[repo]\ncheck = [\"sh\", \"-c\", \"echo checking; grep -q good a || exit 3; test ! -e ../../../litter || touch made\"]\n");
    let err = p.done(&p.commit("bad\n")).unwrap_err();
    assert!(err.contains("exit status: 3"), "{err}");
    assert_eq!((&p.status()["tasks"][0]["phase"], &p.status()["tasks"][0]["head"]), (&json!("Running"), &json!(null)));
    let head = p.commit("good\n");
    std::fs::write(p.dir().join("litter"), "").unwrap();
    assert!(p.done(&head).unwrap_err().contains("made"), "a check that changes files checked something else");
    std::fs::remove_file(p.dir().join("litter")).unwrap();
    std::fs::remove_file(p.worktree().join("made")).unwrap();
    p.git(&p.worktree(), &["checkout", "-q", "HEAD~1"]);
    assert!(p.done(&head).unwrap_err().contains("check it out"), "the check runs on the reported commit");
    p.git(&p.worktree(), &["checkout", "-q", "task/a"]);
    p.done(&head).unwrap();
}

#[test]
fn a_project_check_that_hangs_is_killed() {
    let p = Project::new("[repo]\ncheck = [\"sleep\", \"60\"]\ncheck_timeout_secs = 1\n");
    assert!(p.done(&p.commit("work\n")).unwrap_err().contains("did not finish in 1s"));
}

fn poll(p: &Project, name: &str, env: &[(&str, &Path)]) {
    let mut c = p.command(p.dir(), &["adapter", name, "sync"]);
    c.env("ORCHESTRA_BIN", BIN).env("ORCHESTRA_CONFIG", p.dir().join(".orchestra/orchestra.toml")).envs(env.iter().copied());
    ok(c.output().unwrap());
}

/// Session files as `omp` writes them.
#[test]
fn omp_sessions_report_cost_and_rate_limits() {
    let p = Project::new("");
    p.config("[engine]\nbudget_cents = 200\n");
    let sessions = tempfile::tempdir().unwrap();
    let ws = p.worktree();
    let name = format!("-{}", ws.strip_prefix(p.dir().parent().unwrap()).unwrap().display()).replace('/', "-");
    let dir = sessions.path().join(name);
    let time = |ago: u64| {
        let o = Command::new("date").args(["-u", "-d", &format!("{ago} seconds ago"), "+%Y-%m-%dT%H:%M:%S.123Z"]).output().unwrap();
        String::from_utf8(ok(o).stdout).unwrap().trim().to_string()
    };
    let answer = |usd: f64| json!({"type": "message", "timestamp": time(0), "message": {"role": "assistant", "stopReason": "stop", "usage": {"cost": {"total": usd}}}});
    let file = |name: &str, cwd: &Path, started: u64, entries: &[Value]| {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let head = [json!({"type": "title"}), json!({"type": "session", "cwd": cwd, "timestamp": time(started)})];
        let lines: Vec<String> = head.iter().chain(entries).map(Value::to_string).collect();
        std::fs::write(path, lines.join("\n") + "\n{\"type\":\"mess").unwrap();
    };
    let env = [("HOME", p.dir().parent().unwrap()), ("OMP_SESSIONS", sessions.path())];
    file("own.jsonl", &ws, 0, &[answer(0.5), answer(0.25)]);
    file("own/Sub.jsonl", &ws, 0, &[answer(0.5)]);
    file("elsewhere.jsonl", Path::new("/other"), 0, &[answer(9.0)]);
    file("earlier.jsonl", &ws, 9999, &[answer(9.0)]);
    poll(&p, "omp", &env);
    assert_eq!(p.status()["tasks"][0]["cents"], 125);
    assert_eq!(p.status()["cooldown"], json!({}));

    let refused = json!({"type": "message", "timestamp": time(0), "message": {"role": "assistant", "stopReason": "error", "errorStatus": 429, "errorMessage": "slow down"}});
    file("own.jsonl", &ws, 0, &[refused.clone(), answer(0.75)]);
    poll(&p, "omp", &env);
    assert_eq!(p.status()["cooldown"], json!({}), "it was answered since");
    file("own.jsonl", &ws, 0, &[answer(0.75), refused]);
    poll(&p, "omp", &env);
    assert!(p.status()["cooldown"]["models"].is_u64());

    file("own.jsonl", &ws, 0, &[answer(2.0)]);
    poll(&p, "omp", &env);
    assert_eq!(p.status()["decisions"][0]["kind"], "cost_exceeded");
    let stats = text(&ok(p.orchestra(p.dir(), &["stats"])));
    assert!(stats.contains("spent $2.50") && stats.contains("Escalated"), "{stats}");
}

#[test]
fn a_loaded_host_stops_admission_until_it_has_recovered() {
    let p = Project::new("");
    let proc = tempfile::tempdir().unwrap();
    std::fs::write(proc.path().join("loadavg"), "0.00 0.00 0.00 1/1 1\n").unwrap();
    let pressure = |free_mb: u64| {
        std::fs::write(proc.path().join("meminfo"), format!("MemTotal: 1 kB\nMemAvailable: {} kB\n", free_mb * 1024)).unwrap();
        poll(&p, "host", &[("HOST_PROC", proc.path()), ("HOST_POOLS", Path::new("work")), ("HOST_MIN_DISK_MB", Path::new("0"))]);
        p.status()["pressure"].clone()
    };
    assert_eq!(pressure(2100), json!([]));
    assert_eq!(pressure(2000), json!(["work"]));
    assert_eq!(pressure(2100), json!(["work"]), "not yet clear of the limit");
    assert_eq!(pressure(2600), json!([]));
}
