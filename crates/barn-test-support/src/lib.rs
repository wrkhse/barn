//! Bounded, exclusive scratch roots for tests that bind Unix sockets.
//!
//! Each root is short enough for macOS `sun_path` even under a deep checkout,
//! is created exclusively, and is removed when the guard drops.
//! The guard stores the canonical path so `/tmp` resolves correctly on macOS.

use std::fs::{self, DirBuilder};
use std::io::{self, ErrorKind};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

const MAX_ATTEMPTS: u32 = 16;

/// A short `/tmp` root that exists only while this guard is alive.
#[must_use]
pub struct ScratchRoot {
    path: PathBuf,
}

impl ScratchRoot {
    /// Creates a fresh root `bt-<label>-<pid>-<counter>-<attempt>` with fixed-width ids.
    ///
    /// # Errors
    /// Fails when the filesystem fails or every attempt name is already taken.
    pub fn new(label: &str) -> io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let pid = std::process::id() % 10_000_000;
        for attempt in 0..MAX_ATTEMPTS {
            let counter = NEXT.fetch_add(1, Ordering::Relaxed) % 10_000_000;
            let path =
                PathBuf::from("/tmp").join(format!("bt-{label}-{pid:07}-{counter:07}-{attempt}"));
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => match fs::canonicalize(&path) {
                    Ok(canonical) => return Ok(Self { path: canonical }),
                    Err(error) => {
                        let _ = fs::remove_dir_all(&path);
                        return Err(error);
                    }
                },
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            ErrorKind::AlreadyExists,
            "no free scratch root after bounded attempts",
        ))
    }

    /// The root path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Joins a name under the root.
    #[must_use]
    pub fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for ScratchRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::ScratchRoot;

    #[test]
    fn a_dropped_scratch_root_removes_its_directory() {
        let root = ScratchRoot::new("drop").expect("a scratch root");
        let path = root.path().to_path_buf();
        assert!(path.is_dir(), "the guard creates its root");
        drop(root);
        assert!(!path.exists(), "dropping the guard removes its root");
    }
}
