//! Sets `ORCHESTRA_VERSION`, the text of `orchestra --version`: the package
//! version, followed by the commit it was built from when that is known.

use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo::rerun-if-env-changed=ORCHESTRA_BUILD_COMMIT");
    let commit = std::env::var("ORCHESTRA_BUILD_COMMIT").ok().filter(|c| !c.is_empty()).or_else(commit_from_git);
    let version = env!("CARGO_PKG_VERSION");
    match commit {
        Some(commit) => println!("cargo::rustc-env=ORCHESTRA_VERSION={version} ({commit})"),
        None => println!("cargo::rustc-env=ORCHESTRA_VERSION={version}"),
    }
}

/// `HEAD` of the source tree, `-dirty` when tracked files differ from it, and
/// tells cargo which files can change that answer.
fn commit_from_git() -> Option<String> {
    // Read when run: a script compiled in one directory may be run for another.
    let root = Path::new(&std::env::var_os("CARGO_MANIFEST_DIR")?).join("../..").canonicalize().ok()?;
    // A source archive unpacked inside some other repository is not that
    // repository's commit.
    if Path::new(&git(&root, &["rev-parse", "--show-toplevel"])?).canonicalize().ok()? != root {
        return None;
    }
    let mut commit = git(&root, &["rev-parse", "--short", "HEAD"])?;
    if !git(&root, &["status", "--porcelain", "--untracked-files=no"])?.is_empty() {
        commit.push_str("-dirty");
    }

    // Asked of git, not assumed: in a linked worktree `.git` is a file, `HEAD`
    // and the index live in one directory and the branches in another.
    let git_path = |name: &str| git(&root, &["rev-parse", "--git-path", name]).map(|p| root.join(p));
    for name in ["HEAD", "index", "packed-refs", "reftable"] {
        watch(&git_path(name)?);
    }
    // Fails on a detached `HEAD`, which is watched above.
    if let Some(branch) = git(&root, &["symbolic-ref", "--quiet", "HEAD"]) {
        // A packed branch has no file of its own until the next commit writes
        // one, which shows in the closest directory that does exist.
        watch(git_path(&branch)?.ancestors().find(|p| p.exists())?);
    }
    // Any tracked file can make the tree dirty, or clean again.
    for file in git(&root, &["ls-files", "-z"])?.split_terminator('\0') {
        watch(&root.join(file));
    }
    Some(commit)
}

/// Cargo reruns the script on every build while a watched path is missing, so
/// only existing ones are named.
fn watch(path: &Path) {
    if path.exists() {
        println!("cargo::rerun-if-changed={}", path.display());
    }
}

/// Output of a successful `git` command in `dir`, without the final newline.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    // `status` must not rewrite the index it is watched by.
    let out = Command::new("git").arg("--no-optional-locks").arg("-C").arg(dir).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let mut text = String::from_utf8(out.stdout).ok()?;
    text.truncate(text.trim_end_matches('\n').len());
    Some(text)
}
