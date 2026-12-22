//! `orchestra run`: polls and config edits, through the real binary.

use std::io::BufRead;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const POLICY: &str = "[[pools]]\nname = \"work\"\nmax_sessions = 1\nmax_active = 1\n[[profiles]]\nname = \"w\"\npool = \"work\"\n[routing]\ndefault = \"w\"\n";

fn orchestra(dir: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_orchestra"));
    // The default config path: a bare file name in the current directory.
    c.args(args).current_dir(dir).env_remove("ORCHESTRA_CONFIG").env("BIN", env!("CARGO_BIN_EXE_orchestra"));
    c
}

fn poll(script: &str) -> String {
    format!("{POLICY}[[polls]]\ncmd = [\"sh\", \"-c\", {script:?}]\nevery_secs = 1\n")
}

#[test]
fn a_poll_reports_events_to_the_daemon_that_ran_it() {
    let dir = tempfile::tempdir().unwrap();
    let event = r#"echo '{"type":"main_flake","test":"e2e::login"}' | "$BIN" event"#;
    std::fs::write(dir.path().join("orchestra.toml"), poll(event)).unwrap();
    assert!(orchestra(dir.path(), &["run", "--once"]).status().unwrap().success());
    let out = orchestra(dir.path(), &["--json", "status"]).output().unwrap();
    let status: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(status["decisions"][0]["text"], "e2e::login");
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn a_running_daemon_follows_config_edits_and_survives_a_broken_one() {
    let dir = tempfile::tempdir().unwrap();
    let write = |text: &str| std::fs::write(dir.path().join("orchestra.toml"), text).unwrap();
    let wait = |name: &str| {
        let start = Instant::now();
        while !dir.path().join(name).exists() {
            assert!(start.elapsed() < Duration::from_secs(20), "{name} never appeared");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    write(&poll("touch one"));
    let mut d = Daemon(orchestra(dir.path(), &["run"]).stderr(Stdio::piped()).spawn().unwrap());
    wait("one");
    write("[[pools]");
    // Kept open: the daemon must not lose its stderr.
    let mut log = std::io::BufReader::new(d.0.stderr.take().unwrap()).lines();
    assert!(log.any(|l| l.unwrap().contains("keeping the running config")));
    write(&poll("touch two"));
    wait("two");
}
