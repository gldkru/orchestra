//! The Locktender adapter against the real `orchestra` binary and a fake
//! `locktender` that serves ticket state from a file. Needs `bash` and `jq`.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ADAPTER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../adapters/locktender/orchestra-locktender.sh");

struct World {
    dir: tempfile::TempDir,
}

impl World {
    /// One task, worker running.
    fn new() -> Self {
        let w = World { dir: tempfile::tempdir().unwrap() };
        script(&w.path("locktender"), "case $1 in status) cat \"$FAKE/status.json\" ;; *) echo \"$*\" >>\"$FAKE/calls\" ;; esac");
        let mut policy = String::from(
            "[[pools]]\nname = \"work\"\nmax_sessions = 2\nmax_active = 2\n[[profiles]]\nname = \"w\"\npool = \"work\"\n[routing]\ndefault = \"w\"\n",
        );
        for op in ["create_workspace", "remove_workspace", "start_session", "send_message", "stop_session"] {
            policy += &format!("[handles.{op}]\ncmd = [\"sh\", \"-c\", \"cat >/dev/null; echo h\"]\n");
        }
        for op in ["enqueue", "dequeue"] {
            policy += &format!("[handles.{op}]\ncmd = [{ADAPTER:?}]\n");
        }
        std::fs::write(w.path("orchestra.toml"), policy).unwrap();
        std::fs::write(w.path("tasks.toml"), "[[tasks]]\nkey = \"a\"\ntier = \"S\"\n").unwrap();
        w.orchestra(&["add", w.path("tasks.toml").to_str().unwrap()]);
        w.settle();
        w
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn command(&self, program: &str, args: &[&str]) -> Command {
        let mut c = Command::new(program);
        c.args(args)
            .env("FAKE", self.dir.path())
            .env("ORCHESTRA_BIN", env!("CARGO_BIN_EXE_orchestra"))
            .env("ORCHESTRA_CONFIG", self.path("orchestra.toml"))
            .env("LOCKTENDER_BIN", self.path("locktender"))
            .env("LOCKTENDER_CONFIG", "/etc/lock tender.toml")
            .env("LOCKTENDER_REPO", "local/app");
        c
    }

    fn orchestra(&self, args: &[&str]) -> Output {
        ok(self.command(env!("CARGO_BIN_EXE_orchestra"), args).output().unwrap())
    }

    /// Enough daemon rounds for every effect chain to finish.
    fn settle(&self) {
        for _ in 0..5 {
            self.orchestra(&["run", "--once"]);
        }
    }

    fn sync(&self) {
        ok(self.command(ADAPTER, &["sync"]).output().unwrap());
    }

    fn ticket(&self, status: &str, detail: Option<&str>) {
        let head = (status == "merged").then_some("newmain");
        let ticket = json!({"id": 1, "branch": "task/a", "status": status, "head_sha": head, "rejection_detail": detail});
        std::fs::write(self.path("status.json"), json!({"branch_tickets": [ticket]}).to_string()).unwrap();
    }

    fn status(&self) -> Value {
        serde_json::from_slice(&self.orchestra(&["--json", "status"]).stdout).unwrap()
    }

    fn task(&self) -> (String, u64) {
        let t = &self.status()["tasks"][0];
        (t["phase"].as_str().unwrap().into(), t["rejections"].as_u64().unwrap())
    }

    fn done(&self, head: &str) {
        let session = self.status()["tasks"][0]["worker"].to_string();
        self.orchestra(&["report", "--session", &session, "done", "--branch", "task/a", "--head", head]);
    }
}

fn ok(o: Output) -> Output {
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    o
}

fn script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn tickets_reject_and_land_the_enqueued_head_exactly_once() {
    let w = World::new();
    w.done("h1");
    w.settle();
    let calls = std::fs::read_to_string(w.path("calls")).unwrap();
    assert!(calls.starts_with("enqueue --branch task/a --head h1 --priority "), "{calls}");
    assert!(calls.trim_end().ends_with("--config /etc/lock tender.toml --repo local/app"), "{calls}");

    w.ticket("queued", None);
    w.sync();
    assert_eq!(w.task(), ("Enqueued".into(), 0));

    w.ticket("rejected", Some("conflict: Cargo.lock, src/a.rs"));
    w.sync();
    w.sync();
    let (phase, rejections) = w.task();
    assert_ne!(phase, "Enqueued");
    assert_eq!(rejections, 1, "a repeated sync is not a second rejection");
    let effects = String::from_utf8(w.orchestra(&["--json", "effects", "--all"]).stdout).unwrap();
    assert!(effects.contains("rebase") && effects.contains("Cargo.lock, src/a.rs"), "{effects}");

    // Fixed and approved again, but the new enqueue has not run yet: the
    // ticket still carries the verdict on h1.
    w.settle();
    w.done("h2");
    assert_eq!(w.task(), ("Enqueued".into(), 1));
    w.sync();
    assert_eq!(w.task(), ("Enqueued".into(), 1), "the old verdict must not hit h2");

    w.settle();
    w.ticket("merged", None);
    w.sync();
    assert_eq!(w.task(), ("Landed".into(), 1));
}

#[test]
fn failed_checks_carry_the_log_to_the_worker() {
    let w = World::new();
    w.done("h1");
    w.settle();
    w.ticket("rejected", Some("gate_failed:\ntest x ... FAILED"));
    w.sync();
    let effects = String::from_utf8(w.orchestra(&["--json", "effects", "--all"]).stdout).unwrap();
    assert!(effects.contains("test x ... FAILED") && !effects.contains("gate_failed"), "{effects}");
}

#[test]
fn programs_are_found_on_path_by_default() {
    let w = World::new();
    w.done("h1");
    w.settle();
    w.ticket("merged", None);
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_orchestra"), w.path("orchestra")).unwrap();
    let path = format!("{}:{}", w.dir.path().display(), std::env::var("PATH").unwrap());
    let mut sync = w.command(ADAPTER, &["sync"]);
    ok(sync.env("PATH", path).env_remove("ORCHESTRA_BIN").env_remove("LOCKTENDER_BIN").output().unwrap());
    assert_eq!(w.task(), ("Landed".into(), 0));
}

#[test]
fn an_unreachable_queue_host_is_transient() {
    let w = World::new();
    script(&w.path("ssh"), "exit 255");
    let path = format!("{}:{}", w.dir.path().display(), std::env::var("PATH").unwrap());
    w.done("h1");
    let adapter = |args: &[&str]| {
        let mut c = w.command(ADAPTER, args);
        c.env("PATH", &path).env("LOCKTENDER_SSH", "queue-host").env("ORCHESTRA_OP", "enqueue");
        c
    };
    let effect = w.path("effect.json");
    std::fs::write(&effect, r#"{"id":1,"op":"enqueue","task":"a","branch":"task/a","head":"h1","priority":"p2"}"#).unwrap();
    let out = adapter(&[]).stdin(std::fs::File::open(&effect).unwrap()).output().unwrap();
    assert_eq!(out.status.code(), Some(75));
    let out = adapter(&["sync"]).output().unwrap();
    assert_eq!(out.status.code(), Some(75), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(w.task(), ("Enqueued".into(), 0));
}

#[test]
fn only_main_flakes_enter_through_the_plugin() {
    let w = World::new();
    let send = |body: Value| {
        let f = w.path("event.json");
        std::fs::write(&f, body.to_string()).unwrap();
        ok(w.command(ADAPTER, &["plugin"]).stdin(std::fs::File::open(&f).unwrap()).output().unwrap());
    };
    send(json!({"event": "pr.conflict", "payload": {"branch": "task/a", "conflicting_files": ["x"]}}));
    assert_eq!(w.status()["decisions"], json!([]));
    send(json!({"event": "flaky.main_flake", "payload": {"test_id": "e2e::login"}}));
    assert_eq!(w.status()["decisions"][0]["text"], "e2e::login");
}
