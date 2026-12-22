//! The binary this process was started from, which an upgrade replaces while
//! the process runs.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// Tells one content of a path from another without reading it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileId {
    ino: u64,
    size: u64,
    modified: (i64, i64),
    /// A copy may become executable last.
    mode: u32,
}

impl FileId {
    pub fn of(path: &Path) -> Option<FileId> {
        let m = std::fs::metadata(path).ok()?;
        Some(FileId { ino: m.ino(), size: m.size(), modified: (m.mtime(), m.mtime_nsec()), mode: m.mode() })
    }

    /// The file being executed. Linux knows it even after a replacement;
    /// elsewhere it is what `path()` names, so ask early.
    pub fn running() -> Option<FileId> {
        Self::of(Path::new("/proc/self/exe")).or_else(|| Self::of(path()))
    }
}

/// Where that binary is, and where its replacement will be. Settled at first
/// use: later the system may only know the deleted file. A symlink is kept as
/// one, for an upgrade that points it elsewhere.
pub fn path() -> &'static Path {
    static PATH: LazyLock<PathBuf> = LazyLock::new(|| {
        let name = PathBuf::from(std::env::args_os().next().unwrap_or_default());
        let named = if name.components().count() > 1 {
            Some(name.clone())
        } else {
            std::env::var_os("PATH").and_then(|dirs| std::env::split_paths(&dirs).map(|d| d.join(&name)).find(|p| p.is_file()))
        };
        let named = named.and_then(|p| std::path::absolute(p).ok());
        let Ok(real) = std::env::current_exe() else { return named.unwrap_or(name) };
        // The name is the caller's claim: it counts if it leads to this file.
        let running = FileId::of(Path::new("/proc/self/exe")).or_else(|| FileId::of(&real));
        match named {
            Some(p) if running.is_some() && FileId::of(&p) == running => p,
            // Replaced since the start already.
            _ => match real.to_str().and_then(|p| p.strip_suffix(" (deleted)")) {
                Some(p) if !real.exists() => p.into(),
                _ => real,
            },
        }
    });
    &PATH
}
