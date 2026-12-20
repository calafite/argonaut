// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19
//! temporary workspace fixtures shared by the integration test binaries.

use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// a process-wide counter that provides candidate names for temporary workspaces.
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// owns a temporary workspace and removes it when dropped.
pub struct TempWorkspace {
    /// the filesystem path of the temporary workspace directory.
    pub path: PathBuf,
}

impl TempWorkspace {
    /// creates a unique temporary directory with the requested name prefix.
    ///
    /// candidate creation is atomic, so parallel tests cannot claim the same path.
    /// panics if the operating system cannot create a workspace.
    pub fn new(prefix: &str) -> Self {
        let process_id = std::process::id();
        loop {
            let sequence = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let candidate = std::env::temp_dir().join(format!("{prefix}_{process_id}_{sequence}"));
            match fs::create_dir(&candidate) {
                Ok(()) => return Self { path: candidate },
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("failed to create temporary test workspace: {error}"),
            }
        }
    }

    /// writes a C++ fixture into the workspace and returns its path.
    ///
    /// the caller retains ownership of the workspace and the file is removed with it.
    /// panics if the fixture cannot be written.
    pub fn write_source(&self, filename: &str, contents: &str) -> PathBuf {
        let file_path = self.path.join(filename);
        fs::write(&file_path, contents).expect("failed to write C++ source fixture");
        file_path
    }
}

impl Drop for TempWorkspace {
    /// removes the owned workspace and reports cleanup failures other than absence.
    fn drop(&mut self) {
        match fs::remove_dir_all(&self.path) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                eprintln!("failed to remove temporary test workspace: {error}");
            }
            Ok(()) | Err(_) => {}
        }
    }
}
