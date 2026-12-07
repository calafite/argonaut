use anyhow::{Context, Result};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Monotonic counter used to guarantee unique temporary filenames within a process.
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// RAII guard for a unique temporary file that removes the file when dropped.
pub struct TempFile {
    /// Filesystem path to the owned temporary file.
    path: PathBuf,
}

impl TempFile {
    /// Creates a unique file in the system temp directory, writes `bytes`, flushes, and returns its guard.
    pub fn create(tag: &str, ext: &str, bytes: &[u8]) -> Result<Self> {
        let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let clean_ext = ext.trim_start_matches('.');
        let file_name = if clean_ext.is_empty() {
            format!("argo-{tag}-{pid}-{seq}")
        } else {
            format!("argo-{tag}-{pid}-{seq}.{clean_ext}")
        };
        let path = std::env::temp_dir().join(file_name);

        let open_err = || format!("Failed to create temporary file: {}", path.display());
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .with_context(open_err)?;
        let guard = Self { path };

        let write_err = || format!("Failed to write temporary file: {}", guard.path.display());
        file.write_all(bytes).with_context(write_err)?;

        let flush_err = || format!("Failed to flush temporary file: {}", guard.path.display());
        file.flush().with_context(flush_err)?;

        Ok(guard)
    }

    /// Returns the filesystem path to the temporary file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Writes `content` to a sibling temporary file, preserves permissions, and atomically renames onto `target`.
    pub fn write_atomic(target: &Path, content: &[u8]) -> Result<()> {
        let parent = match target.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir,
            _ => Path::new("."),
        };
        let file_name = target
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_else(|| std::borrow::Cow::Borrowed("file"));
        let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let temp_path = parent.join(format!(
            ".{file_name}.argo.tmp.{}.{seq}",
            std::process::id()
        ));

        let result = Self::write_stage(target, &temp_path, content);
        if result.is_err() {
            let _ = fs::remove_file(&temp_path);
        }
        result
    }

    /// Stages `content` into `temp_path`, copies permissions from `target`, and renames onto `target`.
    fn write_stage(target: &Path, temp_path: &Path, content: &[u8]) -> Result<()> {
        let perms = fs::metadata(target).ok().map(|meta| meta.permissions());

        let open_err = || format!("Failed to create temporary file: {}", temp_path.display());
        let mut temp_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(temp_path)
            .with_context(open_err)?;

        let write_err = || format!("Failed to write temporary file: {}", temp_path.display());
        temp_file.write_all(content).with_context(write_err)?;

        let flush_err = || format!("Failed to flush temporary file: {}", temp_path.display());
        temp_file.flush().with_context(flush_err)?;
        drop(temp_file);

        if let Some(target_perms) = perms {
            let perm_err = || format!("Failed to preserve permissions on {}", temp_path.display());
            fs::set_permissions(temp_path, target_perms).with_context(perm_err)?;
        }

        let rename_err = || format!("Failed to replace target file: {}", target.display());
        fs::rename(temp_path, target).with_context(rename_err)?;
        Ok(())
    }
}

impl Drop for TempFile {
    /// Removes the temporary file, ignoring cleanup errors.
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// RAII guard for a unique temporary directory tree removed when dropped.
pub struct TempDir {
    /// Filesystem path to the owned temporary directory.
    path: PathBuf,
}

impl TempDir {
    /// Creates a unique directory in the system temp directory and returns its guard.
    pub fn create(tag: &str) -> Result<Self> {
        let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir_name = format!("argo-{tag}-{}-{seq}", std::process::id());
        let path = std::env::temp_dir().join(dir_name);

        let dir_err = || format!("Failed to create temporary directory: {}", path.display());
        fs::create_dir(&path).with_context(dir_err)?;
        Ok(Self { path })
    }

    /// Returns the filesystem path to the temporary directory.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    /// Removes the temporary directory tree, ignoring cleanup errors.
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// RAII guard that removes a list of temporary files when dropped.
pub struct TempGuard {
    /// File paths removed on drop.
    paths: Vec<PathBuf>,
}

impl TempGuard {
    /// Creates a guard tracking `paths` for removal on drop.
    pub fn new(paths: Vec<PathBuf>) -> Self {
        Self { paths }
    }
}

impl Drop for TempGuard {
    /// Removes every tracked file, ignoring cleanup errors.
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies `TempFile::create` writes bytes and removes the file when dropped.
    #[test]
    fn temp_file() {
        let saved_path = {
            let file = TempFile::create("unit", "txt", b"hello temp").unwrap();
            let content = fs::read(file.path()).unwrap();
            assert_eq!(content, b"hello temp");
            assert!(file.path().exists());
            file.path().to_path_buf()
        };
        assert!(!saved_path.exists());
    }

    /// Verifies `TempFile::write_atomic` updates target content, preserves mode, and leaves no temp file.
    #[test]
    fn atomic_write() {
        let dir = TempDir::create("atomic").unwrap();
        let target = dir.path().join("sample.txt");
        fs::write(&target, b"old").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::Permissions::from_mode(0o750);
            fs::set_permissions(&target, mode).unwrap();
        }

        TempFile::write_atomic(&target, b"new content").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new content");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = fs::metadata(&target).unwrap();
            assert_eq!(meta.permissions().mode() & 0o777, 0o750);
        }

        let entries: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(entries.len(), 1);
    }

    /// Verifies `TempDir::create` makes a directory and removes its tree on drop.
    #[test]
    fn temp_dir() {
        let saved_dir = {
            let dir = TempDir::create("dirtest").unwrap();
            assert!(dir.path().is_dir());
            let nested = dir.path().join("inner.txt");
            fs::write(&nested, b"data").unwrap();
            dir.path().to_path_buf()
        };
        assert!(!saved_dir.exists());
    }

    /// Verifies `TempGuard` removes all registered paths when dropped.
    #[test]
    fn temp_guard() {
        let dir = TempDir::create("guard").unwrap();
        let first = dir.path().join("one.tmp");
        let second = dir.path().join("two.tmp");
        fs::write(&first, b"1").unwrap();
        fs::write(&second, b"2").unwrap();

        {
            let _guard = TempGuard::new(vec![first.clone(), second.clone()]);
            assert!(first.exists());
            assert!(second.exists());
        }

        assert!(!first.exists());
        assert!(!second.exists());
    }
}
