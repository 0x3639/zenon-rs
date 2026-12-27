//! Exclusive non-blocking OS directory lock using Rust 1.90 stdlib `File::try_lock`.
//!
//! Replaces `fs2` with zero external dependencies and zero `unsafe` code.

#![forbid(unsafe_code)]

use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

/// RAII temporary scratch directory that removes itself on [`Drop`].
///
/// Zero-dependency replacement for `tempfile::TempDir` in unit and integration tests.
#[derive(Debug)]
pub struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    /// Creates a unique empty directory under the OS temporary directory.
    pub fn new(prefix: &str) -> io::Result<Self> {
        let base = std::env::temp_dir();
        let pid = std::process::id();
        for _ in 0..1024 {
            let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = base.join(format!("{prefix}_{pid}_{seq}"));
            match fs::create_dir(&candidate) {
                Ok(()) => return Ok(Self { path: candidate }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "failed to allocate unique scratch directory",
        ))
    }

    /// Returns the path to this scratch directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Error returned when acquiring a [`DirLock`].
#[derive(Debug)]
pub enum FileLockError {
    /// Another process already holds the exclusive lock on the target path.
    Contended(PathBuf),
    /// Underlying filesystem I/O failure.
    Io(io::Error),
}

impl fmt::Display for FileLockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Contended(p) => write!(f, "directory lock already held: {}", p.display()),
            Self::Io(err) => write!(f, "file lock I/O error: {err}"),
        }
    }
}

impl std::error::Error for FileLockError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Contended(_) => None,
            Self::Io(err) => Some(err),
        }
    }
}

impl From<io::Error> for FileLockError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Exclusive process-level lock guard on a file.
///
/// Released automatically on [`Drop`].
#[derive(Debug)]
pub struct DirLock {
    file: File,
    path: PathBuf,
}

impl DirLock {
    /// Acquires an exclusive non-blocking OS lock on `dir.join(lock_name)`.
    pub fn acquire(dir: &Path, lock_name: &str) -> Result<Self, FileLockError> {
        fs::create_dir_all(dir)?;
        Self::lock(dir.join(lock_name), &mut OpenOptions::new())
    }

    /// Acquires the same lock on the file at `path`. If it is new, only its owner has access to it.
    pub fn acquire_private(path: PathBuf) -> Result<Self, FileLockError> {
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        Self::lock(path, &mut options)
    }

    fn lock(path: PathBuf, options: &mut OpenOptions) -> Result<Self, FileLockError> {
        let file = options
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)?;
        match file.try_lock() {
            Ok(()) => Ok(Self { file, path }),
            Err(TryLockError::WouldBlock) => Err(FileLockError::Contended(path)),
            Err(TryLockError::Error(err)) => Err(FileLockError::Io(err)),
        }
    }

    /// Returns the path of the lock file held by this guard.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for DirLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dir_lock_detects_contention_and_releases_on_drop() {
        let dir = ScratchDir::new("zenon_fslock").unwrap();
        let guard1 = DirLock::acquire(dir.path(), "ZENON.LOCK").unwrap();
        assert_eq!(guard1.path(), dir.path().join("ZENON.LOCK"));

        let err = DirLock::acquire(dir.path(), "ZENON.LOCK").unwrap_err();
        assert!(matches!(err, FileLockError::Contended(_)));

        drop(guard1);
        let guard2 = DirLock::acquire(dir.path(), "ZENON.LOCK").unwrap();
        drop(guard2);
    }
}
