//! The project's own git repository: what a worker reports is checked
//! against it, and approved commits are handed to the merge queue from it.

use anyhow::{Context, Result, bail};
use orchestra_core::{Report, Role, SessionId, State};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RepoConfig {
    /// Remote where branches of other machines appear; fetched when a report
    /// names an unknown commit and before a workspace is created.
    pub fetch: Option<String>,
    /// Where the merge queue reads branches: a remote, URL or path. `.` is
    /// this repository.
    pub publish: Option<String>,
}

pub struct Repo<'a> {
    pub cfg: &'a RepoConfig,
    pub dir: &'a Path,
}

impl Repo<'_> {
    /// Output of `git args` in `dir`; an error carries stderr.
    fn git_in(&self, dir: &Path, args: &[&str]) -> Result<String> {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            // Never wait for a password or a dead connection.
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes -o ConnectTimeout=10")
            .env("GIT_HTTP_LOW_SPEED_LIMIT", "1000")
            .env("GIT_HTTP_LOW_SPEED_TIME", "30")
            .output()
            .context("run git")?;
        if !out.status.success() {
            bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        self.git_in(self.dir, args)
    }

    fn commit(&self, rev: &str) -> Option<String> {
        self.git(&["rev-parse", "-q", "--verify", "--end-of-options", &format!("{rev}^{{commit}}")]).ok()
    }

    fn is_ancestor(&self, a: &str, b: &str) -> bool {
        self.git(&["merge-base", "--is-ancestor", a, b]).is_ok()
    }

    pub fn fetch(&self) -> Result<()> {
        match &self.cfg.fetch {
            Some(remote) => self.git(&["fetch", "-q", "--no-tags", remote]).map(drop),
            None => Ok(()),
        }
    }

    /// Full SHA of `head` if it is the tip of `branch` here or on the remote.
    fn tip(&self, branch: &str, head: &str) -> Result<String> {
        let Some(sha) = self.commit(head) else { bail!("commit {head} is not in the repository") };
        let mut tips = vec![format!("refs/heads/{branch}")];
        tips.extend(self.cfg.fetch.iter().map(|r| format!("refs/remotes/{r}/{branch}")));
        let tips: Vec<String> = tips.iter().filter_map(|r| self.commit(r)).collect();
        if tips.contains(&sha) {
            return Ok(sha);
        }
        match tips.first() {
            Some(at) => bail!("branch {branch} is at {at}, the report names {sha}"),
            None => bail!("there is no branch {branch}"),
        }
    }

    /// Check a worker's report and fill in what git knows better: the full
    /// head, the base and the diff size. An error is for the worker to fix
    /// and never reaches the engine. A stale session passes: the engine
    /// answers it.
    pub fn check_done(&self, s: &State, base_ref: &str, session: SessionId, mut r: Report) -> Result<Report> {
        let Some(task) = s.sessions.get(&session).filter(|x| x.role == Role::Worker).map(|x| s.task(x.task)) else {
            return Ok(r);
        };
        if let Some(ws) = task.workspace.as_ref().map(PathBuf::from).filter(|p| p.is_dir()) {
            let changes = self.git_in(&ws, &["status", "--porcelain"])?;
            if !changes.is_empty() {
                bail!("uncommitted changes in {}; commit or remove them:\n{changes}", ws.display());
            }
        }
        r.head = self.tip(&r.branch, &r.head).or_else(|_| {
            self.fetch()?;
            self.tip(&r.branch, &r.head)
        })?;
        let parent = task.stacked_on.and_then(|p| s.task(p).head.clone());
        let onto = parent.as_deref().unwrap_or(base_ref);
        let base = self.git(&["merge-base", onto, &r.head])?;
        if base == r.head {
            bail!("branch {} adds nothing to {onto}", r.branch);
        }
        let stat = self.git(&["diff", "--numstat", &base, &r.head])?;
        // Binary files count as `-`.
        r.diff_lines = stat.lines().flat_map(|l| l.split('\t').take(2)).filter_map(|n| n.parse::<u32>().ok()).sum();
        r.base = Some(base);
        Ok(r)
    }

    /// Full SHA a verdict is about.
    pub fn check_reviewed(&self, head: Option<String>) -> Result<Option<String>> {
        let head = head.context("--head is required: the commit you reviewed")?;
        self.commit(&head).map(Some).with_context(|| format!("commit {head} is not in the repository"))
    }

    /// Put the approved `head` on `branch` where the merge queue looks. A
    /// branch that already moved past `head` is left alone: the queue
    /// refuses it, and rewinding it would lose the newer commits.
    pub fn publish(&self, branch: &str, head: &str) -> Result<()> {
        let Some(to) = &self.cfg.publish else { return Ok(()) };
        let full = format!("refs/heads/{branch}");
        let listed = self.git(&["ls-remote", to, &full])?;
        let at = listed.split_whitespace().next().unwrap_or_default();
        if at == head || (!at.is_empty() && self.is_ancestor(head, at)) {
            return Ok(());
        }
        self.git(&["push", "-q", &format!("--force-with-lease={full}:{at}"), to, &format!("{head}:{full}")]).map(drop)
    }
}
