//! `orchestra.toml`: the engine policy (`orchestra_core::Config`) plus the
//! runtime sections `[runtime]` and `[handles.<op>]`.

use anyhow::{Context, Result, bail};
use orchestra_core::Config;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RuntimeConfig {
    /// SQLite database; relative paths resolve against the config file.
    pub db: PathBuf,
    pub tick_secs: u64,
    pub poll_millis: u64,
    /// Effects executed concurrently (serialized per task).
    pub max_parallel: usize,
    /// Transient adapter failures retried before `EffectFailed`.
    pub max_attempts: u32,
    pub backoff_secs: u64,
    /// An in-flight effect whose executor died is re-run after this.
    pub lease_secs: u64,
    /// Events between state snapshots; replay covers the rest.
    pub snapshot_every: u64,
    /// Markdown board rewritten after every change, if set.
    pub board: Option<PathBuf>,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        RuntimeConfig {
            db: "orchestra.db".into(),
            tick_secs: 60,
            poll_millis: 250,
            max_parallel: 8,
            max_attempts: 5,
            backoff_secs: 15,
            lease_secs: 900,
            snapshot_every: 256,
            board: None,
        }
    }
}

/// One adapter command. The effect JSON arrives on stdin; exit 0 = done
/// (stdout: optional `{"handle": ...}` or a bare first line), exit 75 =
/// transient failure, anything else = permanent failure.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandleConfig {
    pub cmd: Vec<String>,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

fn default_timeout() -> u64 {
    300
}

/// A command the daemon repeats, e.g. to read results from a system that
/// does not push them. It reports through `orchestra event`; the daemon
/// passes its own config in `ORCHESTRA_CONFIG`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PollConfig {
    pub cmd: Vec<String>,
    #[serde(default = "default_every")]
    pub every_secs: u64,
    #[serde(default = "default_poll_timeout")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

fn default_every() -> u64 {
    30
}

fn default_poll_timeout() -> u64 {
    60
}

pub const OPS: [&str; 8] =
    ["create_workspace", "remove_workspace", "start_session", "send_message", "stop_session", "enqueue", "dequeue", "notify"];

#[derive(Clone, Debug)]
pub struct FileConfig {
    pub engine: Config,
    pub runtime: RuntimeConfig,
    pub handles: BTreeMap<String, HandleConfig>,
    pub polls: Vec<PollConfig>,
    pub dir: PathBuf,
    /// The TOML this was parsed from: how the daemon notices an edit.
    pub text: String,
}

impl FileConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        // Absolute: adapters run in it, and `orchestra.toml` alone has an empty parent.
        let dir = std::path::absolute(path)?.parent().map(Path::to_path_buf).unwrap_or_default();
        Self::parse(&text, dir).with_context(|| format!("parse {}", path.display()))
    }

    pub fn parse(text: &str, dir: PathBuf) -> Result<Self> {
        let mut table: toml::Table = toml::from_str(text)?;
        let runtime: RuntimeConfig = match table.remove("runtime") {
            Some(v) => v.try_into()?,
            None => RuntimeConfig::default(),
        };
        let handles: BTreeMap<String, HandleConfig> = match table.remove("handles") {
            Some(v) => v.try_into()?,
            None => BTreeMap::new(),
        };
        if let Some(op) = handles.keys().find(|k| !OPS.contains(&k.as_str())) {
            bail!("unknown handle {op}; expected one of {OPS:?}");
        }
        if let Some((op, _)) = handles.iter().find(|(_, h)| h.cmd.is_empty()) {
            bail!("handle {op}: empty cmd");
        }
        let polls: Vec<PollConfig> = match table.remove("polls") {
            Some(v) => v.try_into()?,
            None => Vec::new(),
        };
        if polls.iter().any(|p| p.cmd.is_empty()) {
            bail!("polls: empty cmd");
        }
        let engine: Config = toml::Value::Table(table).try_into()?;
        engine.validate().map_err(anyhow::Error::msg)?;
        Ok(FileConfig { engine, runtime, handles, polls, dir, text: text.to_string() })
    }

    pub fn resolve(&self, p: &Path) -> PathBuf {
        if p.is_absolute() { p.to_path_buf() } else { self.dir.join(p) }
    }
}
