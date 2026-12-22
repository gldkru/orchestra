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
        let p = Project(tempfile::tempdir().unwrap());
        p.git(p.dir(), &["init", "-q", "-b", "main"]);
        std::fs::write(p.dir().join("a"), "1\n").unwrap();
        std::fs::write(p.dir().join(".gitignore"), "wt/\n").unwrap();
        p.git(p.dir(), &["add", "."]);
        p.git(p.dir(), &["commit", "-qm", "init"]);
        ok(p.orchestra(p.dir(), &["init"]));
        p.config(extra);
        std::fs::write(p.dir().join(".orchestra/tasks/t.toml"), "[[tasks]]\nkey = \"a\"\ntier = \"S\"\n").unwrap();
        ok(p.orchestra(p.dir(), &["add", ".orchestra/tasks/t.toml"]));
        for _ in 0..3 {
            ok(p.orchestra(p.dir(), &["run", "--once"]));
        }
        assert_eq!(p.status()["tasks"][0]["phase"], "Running");
        p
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
        let session = self.status()["tasks"][0]["worker"].to_string();
        let o = self.orchestra(&self.worktree(), &["report", "--session", &session, "done", "--branch", "task/a", "--head", head]);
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
    let lock = p.dir().join(".orchestra/state.run");
    let _ = std::fs::remove_file(&lock);
    let run = Running(p.command(p.dir(), &["run"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap());
    let start = Instant::now();
    while !lock.exists() {
        assert!(start.elapsed() < Duration::from_secs(20), "run did not start");
        std::thread::sleep(Duration::from_millis(5));
    }
    run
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
