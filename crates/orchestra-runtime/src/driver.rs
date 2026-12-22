//! Subprocess adapters: one command per effect op, JSON on stdin, exit code
//! classifies the result. Same contract as Git hooks or Terraform
//! providers: any language, crash- and timeout-isolated.

use crate::config::{FileConfig, HandleConfig, PollConfig};
use orchestra_core::Outgoing;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

/// EX_TEMPFAIL from sysexits.h: retry later.
pub const EXIT_TRANSIENT: i32 = 75;

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Done { handle: Option<String> },
    Transient(String),
    Permanent(String),
}

/// Run `handle` for `o`.
pub fn run(handle: &HandleConfig, o: &Outgoing, fc: &FileConfig) -> Outcome {
    let input = match serde_json::to_vec(o) {
        Ok(v) => v,
        Err(e) => return Outcome::Permanent(format!("encode effect: {e}")),
    };
    let context = [("ORCHESTRA_OP", o.effect.handle_name().to_string()), ("ORCHESTRA_EFFECT_ID", o.id.to_string())];
    exec(&handle.cmd, &handle.env, &context, &input, handle.timeout_secs, fc)
}

/// Run one round of `poll`.
pub fn run_poll(poll: &PollConfig, fc: &FileConfig) -> Outcome {
    exec(&poll.cmd, &poll.env, &[], &[], poll.timeout_secs, fc)
}

/// How adapters and agents call back: this binary with this config. Taken at
/// first use, before an upgrade can replace the file.
static EXE: LazyLock<Option<PathBuf>> = LazyLock::new(|| std::env::current_exe().ok());

/// Wait for a child that leads its own process group; `None` = killed after
/// `timeout_secs`. The rest of the group goes in either case.
pub(crate) fn wait(child: &mut Child, timeout_secs: u64) -> std::io::Result<Option<ExitStatus>> {
    let pid = child.id() as i32;
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let status = loop {
        match child.try_wait()? {
            Some(st) => break Some(st),
            None if Instant::now() >= deadline => {
                // SAFETY: signalling our own child's process group.
                unsafe { libc::kill(-pid, libc::SIGKILL) };
                child.wait()?;
                break None;
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    // Reap stragglers that outlived the leader.
    // SAFETY: as above.
    unsafe { libc::kill(-pid, libc::SIGKILL) };
    Ok(status)
}

/// The child gets its own process group, which is killed whole on timeout,
/// so adapters cannot leave orphans behind.
fn exec(
    argv: &[String],
    env: &BTreeMap<String, String>,
    context: &[(&str, String)],
    input: &[u8],
    timeout_secs: u64,
    fc: &FileConfig,
) -> Outcome {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .current_dir(&fc.dir)
        .env("ORCHESTRA_CONFIG", &fc.path)
        .env("ORCHESTRA_BASE_REF", &fc.engine.engine.base_ref)
        .envs(EXE.as_ref().map(|p| ("ORCHESTRA_BIN", p)))
        .envs(&fc.env)
        .envs(env)
        .envs(context.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Outcome::Permanent(format!("spawn {}: {e}", argv[0])),
    };
    // Small payloads: write all, close stdin, then drain on threads so a
    // chatty child cannot block on a full pipe.
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input);
    }
    let mut out_pipe = child.stdout.take().expect("piped");
    let mut err_pipe = child.stderr.take().expect("piped");
    let out = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = out_pipe.read_to_end(&mut b);
        b
    });
    let err = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = err_pipe.read_to_end(&mut b);
        b
    });
    let status = match wait(&mut child, timeout_secs) {
        Ok(status) => status,
        Err(e) => return Outcome::Transient(format!("wait: {e}")),
    };
    let stdout = String::from_utf8_lossy(&out.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&err.join().unwrap_or_default()).into_owned();
    let tail = |s: &str| s.lines().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
    match status {
        None => Outcome::Transient(format!("timeout after {timeout_secs}s")),
        Some(st) if st.success() => Outcome::Done { handle: parse_handle(&stdout) },
        Some(st) if st.code() == Some(EXIT_TRANSIENT) => Outcome::Transient(tail(&stderr)),
        Some(st) => Outcome::Permanent(format!("{st}: {}", tail(&stderr))),
    }
}

/// `{"handle": "..."}` or the first non-empty line; nothing = no handle.
fn parse_handle(stdout: &str) -> Option<String> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
        return v.get("handle").and_then(|h| h.as_str()).map(str::to_string);
    }
    trimmed.lines().next().map(str::to_string)
}
