//! `run` becomes the new version when its binary is replaced (RFC 0004 §6):
//! same process, same output, same lock.

use crate::run::stopped;
use anyhow::{Context, Result, bail};
use orchestra_core::EffectId;
use orchestra_runtime::driver::{self, Outcome};
use orchestra_runtime::exe::{self, FileId};
use orchestra_runtime::{FileConfig, NewerFormat, Store, VERSION};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// `<pid>:<fd>` of the held run lock, from one version of `run` to the next.
const LOCK_ENV: &str = "ORCHESTRA_RUN_LOCK";
const ACCEPT_SECS: u64 = 60;

pub const STOP_SIGNALS: [libc::c_int; 2] = [libc::SIGINT, libc::SIGTERM];

/// Block the stop signals, or let them through. A blocked one stays pending,
/// also across `exec`.
pub fn hold_signals(hold: bool) {
    let how = if hold { libc::SIG_BLOCK } else { libc::SIG_UNBLOCK };
    // SAFETY: `set` is initialized by `sigemptyset` before its use.
    unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for signal in STOP_SIGNALS {
            libc::sigaddset(&mut set, signal);
        }
        libc::pthread_sigmask(how, &set, std::ptr::null_mut());
    }
}

/// Should children of this process inherit `fd`?
fn inherit(fd: RawFd, yes: bool) -> bool {
    // SAFETY: changes one flag of a descriptor; fails on a closed one.
    unsafe { libc::fcntl(fd, libc::F_SETFD, if yes { 0 } else { libc::FD_CLOEXEC }) == 0 }
}

/// The run lock this process already holds from before its `exec`. Call first
/// in `main`: no child may get it.
pub fn inherited_lock() -> Option<File> {
    let value = std::env::var(LOCK_ENV).ok()?;
    // SAFETY: no other thread runs yet.
    unsafe { std::env::remove_var(LOCK_ENV) };
    let (pid, fd) = value.split_once(':')?;
    let fd = fd.parse().ok()?;
    if pid.parse() != Ok(std::process::id()) || !inherit(fd, false) {
        return None;
    }
    // SAFETY: open, and with this pid only `Upgrade::exec` can have left it,
    // for this one owner.
    Some(unsafe { File::from_raw_fd(fd) })
}

/// The answer to an older `run` that asks before it becomes this version.
/// `db` is the database it works on.
pub fn accept(fc: &FileConfig, db: &Path) -> Result<()> {
    let own = fc.resolve(&fc.runtime.db);
    if own != db {
        bail!("[runtime] db is {} now; the active `run` stays with {}", own.display(), db.display());
    }
    Store::accept(db, fc.engine.clone())?;
    println!("orchestra {VERSION}");
    Ok(())
}

pub struct Upgrade {
    exe: &'static Path,
    running: FileId,
    db: PathBuf,
    config: PathBuf,
    /// Held for as long as `run` works.
    lock: File,
    /// Another binary than the running one, with the config it would read,
    /// and whether it was tried.
    seen: Option<(FileId, String, bool)>,
}

impl Upgrade {
    /// Takes the run lock with `lock`, once the running binary is known: from
    /// then on a replacement is noticed, also where the system cannot name
    /// the file being executed.
    pub fn new(fc: &FileConfig, lock: impl FnOnce() -> Result<File>) -> Result<Self> {
        let exe = exe::path();
        let running = FileId::running().with_context(|| format!("find the running binary, {}", exe.display()))?;
        Ok(Upgrade { exe, running, db: fc.resolve(&fc.runtime.db), config: fc.path.clone(), lock: lock()?, seen: None })
    }

    /// Between two rounds: become the new binary once two rounds saw the same
    /// one. Returns if there is none, if it cannot take over (said once per
    /// binary and config), or if a stop signal has arrived.
    pub fn look(&mut self, fc: &FileConfig) {
        let Some(file) = FileId::of(self.exe).filter(|f| *f != self.running) else {
            self.seen = None;
            return;
        };
        let Ok(text) = std::fs::read_to_string(&fc.path) else { return };
        match &mut self.seen {
            Some((f, t, tried)) if *f == file && *t == text => {
                if std::mem::replace(tried, true) {
                    return;
                }
            }
            _ => {
                self.seen = Some((file, text, false));
                return;
            }
        }
        if let Err(e) = self.ask().and_then(|version| self.exec(&version)) {
            eprintln!("cannot upgrade to the new {}: {e:#}; staying on orchestra {VERSION}", self.exe.display());
        }
    }

    /// The database belongs to a newer version already: become it at once, or
    /// give up. Returns `Ok` only for a stop signal.
    pub fn required(&self, newer: NewerFormat) -> Result<()> {
        let version = if FileId::of(self.exe) == Some(self.running) {
            Err(anyhow::anyhow!("{} is still orchestra {VERSION}", self.exe.display()))
        } else {
            self.ask()
        };
        let acks = newer.unrecorded.iter().filter_map(|(id, outcome)| ack(*id, outcome));
        match version {
            Ok(version) => {
                for args in acks {
                    let done = Command::new(self.exe).arg("--config").arg(&self.config).args(&args).stdin(Stdio::null()).output();
                    match done {
                        Ok(o) if o.status.success() => {}
                        Ok(o) => eprintln!("{args:?}: {}", String::from_utf8_lossy(&o.stderr).trim()),
                        Err(e) => eprintln!("{args:?}: {e}"),
                    }
                }
                self.exec(&version).context(newer)
            }
            Err(e) => {
                for args in acks {
                    eprintln!("carried out but not recorded; with the new version: orchestra {args:?}");
                }
                Err(e.context(newer).context("`run` stops; start it again with the version named below"))
            }
        }
    }

    /// Ask the new binary whether it accepts this command line, config and
    /// database; its version if so. One that does not know the question, any
    /// before 0.3 or no orchestra at all, fails it.
    fn ask(&self) -> Result<String> {
        let mut cmd = Command::new(self.exe);
        cmd.args(std::env::args_os().skip(1)).arg("--accept").arg(&self.db);
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
        let mut tries = 0;
        let mut child = loop {
            match cmd.spawn() {
                // Whoever copied it has not closed it yet.
                Err(e) if e.kind() == ErrorKind::ExecutableFileBusy && tries < 20 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(100));
                }
                child => break child.context("start it")?,
            }
        };
        let status = driver::wait(&mut child, ACCEPT_SECS)?.with_context(|| format!("no answer in {ACCEPT_SECS}s"))?;
        // A few lines at most, which the pipes have kept.
        let (mut out, mut err) = (String::new(), String::new());
        child.stdout.take().expect("piped").read_to_string(&mut out)?;
        child.stderr.take().expect("piped").read_to_string(&mut err)?;
        match out.trim().strip_prefix("orchestra ") {
            Some(version) if status.success() => Ok(version.to_string()),
            _ => bail!("it does not accept this project ({status}): {}", err.trim()),
        }
    }

    /// Become the binary at `exe`. Returns `Ok` if a stop signal came first,
    /// an error if the system refused; this version can go on after both.
    fn exec(&self, version: &str) -> Result<()> {
        // From here a signal waits for the new version to handle it.
        hold_signals(true);
        if stopped() {
            hold_signals(false);
            return Ok(());
        }
        eprintln!("upgrading `run`: orchestra {VERSION} -> {version}");
        let fd = self.lock.as_raw_fd();
        inherit(fd, true);
        let e = Command::new(self.exe).args(std::env::args_os().skip(1)).env(LOCK_ENV, format!("{}:{fd}", std::process::id())).exec();
        inherit(fd, false);
        // SAFETY: `exec` has reset what Rust sets at start: writing to a child
        // that is gone must stay an error, not the end of this process.
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
        hold_signals(false);
        Err(e).context("exec")
    }
}

/// `orchestra ack` for an effect's final result. One to be retried has none:
/// it runs again when its lease ends.
fn ack(id: EffectId, outcome: &Outcome) -> Option<Vec<String>> {
    let mut args = vec!["ack".to_string(), id.to_string()];
    match outcome {
        Outcome::Done { handle } => args.extend(handle.iter().map(|h| format!("--handle={h}"))),
        Outcome::Permanent(e) => args.push(format!("--fail={e}")),
        Outcome::Transient(_) => return None,
    }
    Some(args)
}
