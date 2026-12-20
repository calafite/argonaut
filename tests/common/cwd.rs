// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19
//! serialized current-directory changes for tests that share one process.
//!
//! the working directory is process-wide state, so every change goes through one lock.
//! a test that needs a stable view of the directory must hold that lock for the whole
//! observation, including the moment after a restore.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

/// a process-wide lock that serializes tests that change the current directory.
static CWD_LOCK: Mutex<()> = Mutex::new(());

/// acquires the process-wide directory lock and blocks until it is free.
///
/// a poisoned lock is recovered because the lock protects process state, not data.
/// the returned guard releases the lock when dropped.
pub(crate) fn lock_cwd() -> MutexGuard<'static, ()> {
    match CWD_LOCK.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// restores the directory that was current before the guard was created.
///
/// the caller must already hold the directory lock for the whole lifetime of the value,
/// otherwise another test can observe or overwrite the temporary directory.
pub(crate) struct DirRestore {
    /// the working directory captured before entering the target directory.
    original_dir: PathBuf,
}

impl DirRestore {
    /// captures the current directory and switches to the requested one.
    ///
    /// panics if the current directory cannot be read or changed.
    pub(crate) fn enter(target: &Path) -> Self {
        let original_dir =
            std::env::current_dir().expect("failed to query current working directory");
        std::env::set_current_dir(target).expect("failed to switch current working directory");
        Self { original_dir }
    }

    /// returns the directory that will be restored on drop.
    pub(crate) fn original_dir(&self) -> &Path {
        &self.original_dir
    }
}

impl Drop for DirRestore {
    /// switches back to the captured directory and reports failure without panicking.
    fn drop(&mut self) {
        if let Err(error) = std::env::set_current_dir(&self.original_dir) {
            eprintln!("failed to restore current working directory: {error}");
        }
    }
}

/// holds the current-directory lock until the original directory is restored.
///
/// field order is part of the contract: the restore field drops first, so the directory
/// is back in place before the lock field releases other tests.
pub struct CwdGuard {
    /// restores the original directory when the guard is dropped.
    restore: DirRestore,
    /// the lock that prevents another test from changing the process directory.
    _lock: MutexGuard<'static, ()>,
}

impl CwdGuard {
    /// locks process-wide directory changes and enters the requested directory.
    ///
    /// panics if the current directory cannot be read or changed.
    pub fn enter(target: &Path) -> Self {
        let lock = lock_cwd();
        let restore = DirRestore::enter(target);
        Self {
            restore,
            _lock: lock,
        }
    }

    /// returns the directory that will be restored when the guard is dropped.
    pub(crate) fn original_dir(&self) -> &Path {
        self.restore.original_dir()
    }
}
