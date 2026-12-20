// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19
use anyhow::{Context, Result};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// monotonic counter used to guarantee unique temporary filenames within a process.
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// RAII guard for a unique temporary file that removes the file when dropped.
pub struct TempFile {
    /// filesystem path to the owned temporary file.
    path: PathBuf,
}

impl TempFile {
    /// creates a unique file in the system temp directory, writes `bytes`, flushes, and returns its guard.
    pub fn create(tag: &str, ext: &str, bytes: &[u8]) -> Result<Self> {
        let sequence = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let process_id = std::process::id();
        let cleaned_extension = ext.trim_start_matches('.');
        let file_name = if cleaned_extension.is_empty() {
            format!("argo-{tag}-{process_id}-{sequence}")
        } else {
            format!("argo-{tag}-{process_id}-{sequence}.{cleaned_extension}")
        };
        let path = std::env::temp_dir().join(file_name);

        let open_error = || format!("Failed to create temporary file: {}", path.display());
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .with_context(open_error)?;
        let guard = Self { path };

        let write_error = || format!("Failed to write temporary file: {}", guard.path.display());
        file.write_all(bytes).with_context(write_error)?;

        let flush_error = || format!("Failed to flush temporary file: {}", guard.path.display());
        file.flush().with_context(flush_error)?;

        Ok(guard)
    }

    /// returns the filesystem path to the temporary file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// writes `content` to a sibling temporary file, preserves permissions, and atomically renames onto `target`.
    pub fn write_atomic(target: &Path, content: &[u8]) -> Result<()> {
        let parent = match target.parent() {
            Some(temp_dir) if !temp_dir.as_os_str().is_empty() => temp_dir,
            _ => Path::new("."),
        };
        let file_name = target
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_else(|| std::borrow::Cow::Borrowed("file"));
        let sequence = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let temp_path = parent.join(format!(
            ".{file_name}.argo.tmp.{}.{sequence}",
            std::process::id()
        ));

        match Self::write_stage(target, &temp_path, content) {
            Ok(()) => Ok(()),
            Err(write_error) => match fs::remove_file(&temp_path) {
                Ok(()) => Err(write_error),
                Err(cleanup_error) if cleanup_error.kind() == std::io::ErrorKind::NotFound => {
                    Err(write_error)
                }
                Err(cleanup_error) => Err(write_error.context(format!(
                    "Failed to remove temporary file {} after write failure: {}",
                    temp_path.display(),
                    cleanup_error
                ))),
            },
        }
    }

    /// reads the target permissions, treating only a missing target as having no permissions.
    ///
    /// the path is returned unchanged; other metadata failures are preserved with context.
    fn target_permissions(target: &Path) -> Result<Option<fs::Permissions>> {
        match fs::metadata(target) {
            Ok(metadata) => Ok(Some(metadata.permissions())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => {
                let error_message =
                    format!("Failed to inspect target permissions: {}", target.display());
                Err(error).context(error_message)
            }
        }
    }

    /// stages `content` into `temp_path`, copies permissions from `target`, and renames onto `target`.
    fn write_stage(target: &Path, temp_path: &Path, content: &[u8]) -> Result<()> {
        let permissions = Self::target_permissions(target)?;

        let open_error = || format!("Failed to create temporary file: {}", temp_path.display());
        let mut temp_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(temp_path)
            .with_context(open_error)?;

        let write_error = || format!("Failed to write temporary file: {}", temp_path.display());
        temp_file.write_all(content).with_context(write_error)?;

        let flush_error = || format!("Failed to flush temporary file: {}", temp_path.display());
        temp_file.flush().with_context(flush_error)?;
        drop(temp_file);

        if let Some(target_permissions) = permissions {
            let permission_error =
                || format!("Failed to preserve permissions on {}", temp_path.display());
            fs::set_permissions(temp_path, target_permissions).with_context(permission_error)?;
        }

        let rename_error = || format!("Failed to replace target file: {}", target.display());
        fs::rename(temp_path, target).with_context(rename_error)?;
        Ok(())
    }
}

impl Drop for TempFile {
    /// removes the temporary file, ignoring cleanup errors.
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// RAII guard for a unique temporary directory tree removed when dropped.
pub struct TempDir {
    /// filesystem path to the owned temporary directory.
    path: PathBuf,
}

impl TempDir {
    /// creates a unique directory in the system temp directory and returns its guard.
    pub fn create(tag: &str) -> Result<Self> {
        let sequence = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir_name = format!("argo-{tag}-{}-{sequence}", std::process::id());
        let path = std::env::temp_dir().join(dir_name);

        let directory_error =
            || format!("Failed to create temporary directory: {}", path.display());
        fs::create_dir(&path).with_context(directory_error)?;
        Ok(Self { path })
    }

    /// returns the filesystem path to the temporary directory.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    /// removes the temporary directory tree, ignoring cleanup errors.
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// RAII guard that removes a list of temporary files when dropped.
pub struct TempGuard {
    /// file paths removed on drop.
    paths: Vec<PathBuf>,
}

impl TempGuard {
    /// creates a guard tracking `paths` for removal on drop.
    pub fn new(paths: Vec<PathBuf>) -> Self {
        Self { paths }
    }
}

impl Drop for TempGuard {
    /// removes every tracked file, ignoring cleanup errors.
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = fs::remove_file(path);
        }
    }
}

/// tests temporary resource lifetimes and atomic writes.
#[cfg(test)]
mod tests {
    use super::*;

    /// verifies `TempFile::create` writes bytes and removes the file when dropped.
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

    /// verifies `TempFile::write_atomic` updates target content, preserves mode, and leaves no temp file.
    #[test]
    fn atomic_write() {
        let temp_dir = TempDir::create("atomic").unwrap();
        let target = temp_dir.path().join("sample.txt");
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
            let metadata = fs::metadata(&target).unwrap();
            assert_eq!(metadata.permissions().mode() & 0o777, 0o750);
        }

        let entries: Vec<_> = fs::read_dir(temp_dir.path()).unwrap().collect();
        assert_eq!(entries.len(), 1);
    }

    /// verifies `TempDir::create` makes a directory and removes its tree on drop.
    #[test]
    fn temp_dir() {
        let saved_directory = {
            let temp_dir = TempDir::create("dirtest").unwrap();
            assert!(temp_dir.path().is_dir());
            let nested = temp_dir.path().join("inner.txt");
            fs::write(&nested, b"data").unwrap();
            temp_dir.path().to_path_buf()
        };
        assert!(!saved_directory.exists());
    }

    /// tracked temporary files are removed when the guard is dropped.
    #[test]
    fn temp_guard() {
        let temp_dir = TempDir::create("guard").unwrap();
        let first = temp_dir.path().join("one.tmp");
        let second = temp_dir.path().join("two.tmp");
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

    /// atomic writes preserve symlinks when metadata inspection fails.
    #[cfg(unix)]
    #[test]
    fn symlink_error() {
        use std::os::unix::fs::symlink;

        let temp_dir = TempDir::create("symlink_loop").expect("temporary directory should exist");
        let first_link = temp_dir.path().join("first");
        let second_link = temp_dir.path().join("second");
        symlink(&second_link, &first_link).expect("first symlink should be created");
        symlink(&first_link, &second_link).expect("second symlink should be created");

        let result = TempFile::write_atomic(&first_link, b"new content");

        assert!(result.is_err());
        assert!(
            fs::symlink_metadata(&first_link)
                .expect("first symlink metadata should be available")
                .file_type()
                .is_symlink()
        );
    }
}
