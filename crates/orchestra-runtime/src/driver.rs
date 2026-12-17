//! Subprocess adapters: one command per effect op, JSON on stdin, exit code
//! classifies the result. Same contract as Git hooks or Terraform
//! providers: any language, crash- and timeout-isolated.

use crate::config::HandleConfig;
use orchestra_core::Outgoing;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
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

/// Run `handle` for `o`. The child gets its own process group, which is
/// killed whole on timeout, so adapters cannot leave orphans behind.
pub fn run(handle: &HandleConfig, o: &Outgoing, cwd: &std::path::Path) -> Outcome {
    let input = match serde_json::to_vec(o) {
        Ok(v) => v,
        Err(e) => return Outcome::Permanent(format!("encode effect: {e}")),
    };
    let mut cmd = Command::new(&handle.cmd[0]);
    cmd.args(&handle.cmd[1..])
        .current_dir(cwd)
        .envs(&handle.env)
        .env("ORCHESTRA_OP", o.effect.handle_name())
        .env("ORCHESTRA_EFFECT_ID", o.id.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Outcome::Permanent(format!("spawn {}: {e}", handle.cmd[0])),
    };
    let pid = child.id() as i32;
    // Small payloads: write all, close stdin, then drain on threads so a
    // chatty child cannot block on a full pipe.
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&input);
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
    let deadline = Instant::now() + Duration::from_secs(handle.timeout_secs);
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
        None => Outcome::Transient(format!("timeout after {}s", handle.timeout_secs)),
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
