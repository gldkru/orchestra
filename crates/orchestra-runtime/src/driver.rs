//! Subprocess adapters: one command per effect op, JSON on stdin, exit code
//! classifies the result. Same contract as Git hooks or Terraform
//! providers: any language, crash- and timeout-isolated.

use crate::config::{HandleConfig, PollConfig};
use orchestra_core::Outgoing;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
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
pub fn run(handle: &HandleConfig, o: &Outgoing, cwd: &Path) -> Outcome {
    let input = match serde_json::to_vec(o) {
        Ok(v) => v,
        Err(e) => return Outcome::Permanent(format!("encode effect: {e}")),
    };
    let context = [("ORCHESTRA_OP", o.effect.handle_name().to_string()), ("ORCHESTRA_EFFECT_ID", o.id.to_string())];
    exec(&handle.cmd, &handle.env, context, &input, handle.timeout_secs, cwd)
}

/// Run one round of `poll`; `config` is the file the daemon runs with.
pub fn run_poll(poll: &PollConfig, config: &Path, cwd: &Path) -> Outcome {
    let context = [("ORCHESTRA_CONFIG", config.display().to_string())];
    exec(&poll.cmd, &poll.env, context, &[], poll.timeout_secs, cwd)
}

/// The child gets its own process group, which is killed whole on timeout,
/// so adapters cannot leave orphans behind.
fn exec<const N: usize>(
    argv: &[String],
    env: &BTreeMap<String, String>,
    context: [(&str, String); N],
    input: &[u8],
    timeout_secs: u64,
    cwd: &Path,
) -> Outcome {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .current_dir(cwd)
        .envs(env)
        .envs(context)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Outcome::Permanent(format!("spawn {}: {e}", argv[0])),
    };
    let pid = child.id() as i32;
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
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if Instant::now() >= deadline => {
                // SAFETY: signalling our own child's process group.
                unsafe { libc::kill(-pid, libc::SIGKILL) };
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Outcome::Transient(format!("wait: {e}")),
        }
    };
    // Reap stragglers that outlived the leader.
    unsafe { libc::kill(-pid, libc::SIGKILL) };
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
