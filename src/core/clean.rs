// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

/// name of the Argonaut local cache directory.
const CACHE_DIR: &str = ".argo";

/// directory names skipped during recursive cache discovery.
const SKIPPED_DIRS: [&str; 2] = [".git", "target"];

/// options controlling how `.argo` cache cleanup discovers and removes artifacts.
#[derive(Debug, Clone, Copy, Default)]
pub struct CleanOptions {
    /// remove entire `.argo` directories including saved tests and profiles.
    pub all: bool,
    /// recursively scan nested subdirectories instead of only the root and immediate children.
    pub recursive: bool,
    /// report matching caches and reclaimable size without modifying the filesystem.
    pub dry_run: bool,
}

/// aggregated statistics produced by a cache cleanup pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CleanSummary {
    /// number of `.argo` cache directories inspected.
    pub caches_visited: usize,
    /// number of files deleted or marked for deletion.
    pub files_removed: usize,
    /// number of directories deleted or marked for deletion.
    pub dirs_removed: usize,
    /// total file size in bytes freed or reclaimable.
    pub bytes_freed: u64,
}

/// service responsible for cleaning regenerable artifacts and `.argo` caches.
pub struct Cleaner;

impl Cleaner {
    /// cleans `.argo` caches under `root` according to `options` and returns summary statistics.
    pub fn clean_dir(root: &Path, options: CleanOptions) -> Result<CleanSummary> {
        let caches = Self::discover_caches(root, options.recursive)?;
        let mut summary = CleanSummary::default();

        for cache_dir in caches {
            summary.caches_visited += 1;
            if options.all {
                Self::clean_all(&cache_dir, options.dry_run, &mut summary)?;
            } else {
                Self::clean_build(&cache_dir, options.dry_run, &mut summary)?;
            }
        }

        Ok(summary)
    }

    /// executes cache cleanup from the current working directory and prints a ui summary.
    pub fn execute_clean(all: bool, recursive: bool, dry_run: bool) -> Result<()> {
        let working_directory =
            std::env::current_dir().context("Failed to resolve current working directory")?;
        let options = CleanOptions {
            all,
            recursive,
            dry_run,
        };
        let summary = Self::clean_dir(&working_directory, options)?;

        Ui::section(if dry_run {
            "Cache Cleanup (Dry Run)"
        } else {
            "Cache Cleanup"
        });

        if summary.caches_visited == 0 {
            Ui::info("No .argo cache directories found.");
            return Ok(());
        }

        Ui::meta("Caches", summary.caches_visited);
        Ui::meta("Files", summary.files_removed);
        if all {
            Ui::meta("Dirs", summary.dirs_removed);
        }
        Ui::meta("Size", Ui::format_bytes(summary.bytes_freed));

        if dry_run {
            Ui::info("Dry run only; no files or directories were removed.");
        } else if summary.files_removed == 0 && summary.dirs_removed == 0 {
            Ui::ok("Caches are already clean.");
        } else {
            Ui::ok("Cleanup complete.");
        }

        Ok(())
    }

    /// discovers `.argo` directories under `root`, optionally recursing into nested trees.
    fn discover_caches(root: &Path, recursive: bool) -> Result<Vec<PathBuf>> {
        let mut caches = Vec::new();
        if !root.is_dir() {
            return Ok(caches);
        }

        if recursive {
            Self::walk_recursive(root, &mut caches)?;
            caches.sort();
            return Ok(caches);
        }

        let root_cache = root.join(CACHE_DIR);
        if root_cache.is_dir() {
            caches.push(root_cache);
        }

        let read_error = || format!("Failed to read directory {}", root.display());
        let entries = fs::read_dir(root).with_context(read_error)?;
        for entry in entries {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if !file_type.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let name_text = name.to_string_lossy();
            if name_text == CACHE_DIR || SKIPPED_DIRS.contains(&name_text.as_ref()) {
                continue;
            }
            let child_cache = entry.path().join(CACHE_DIR);
            if child_cache.is_dir() {
                caches.push(child_cache);
            }
        }

        caches.sort();
        Ok(caches)
    }

    /// recursively traverses `dir` to locate `.argo` caches while skipping `.git` and `target`.
    fn walk_recursive(dir: &Path, caches: &mut Vec<PathBuf>) -> Result<()> {
        let read_error = || format!("Failed to read directory {}", dir.display());
        let entries = fs::read_dir(dir).with_context(read_error)?;
        for entry in entries {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if !file_type.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let name_text = name.to_string_lossy();
            if name_text == CACHE_DIR {
                caches.push(entry.path());
                continue;
            }
            if SKIPPED_DIRS.contains(&name_text.as_ref()) {
                continue;
            }
            Self::walk_recursive(&entry.path(), caches)?;
        }
        Ok(())
    }

    /// measures and optionally deletes an entire `.argo` cache directory.
    fn clean_all(cache_dir: &Path, dry_run: bool, summary: &mut CleanSummary) -> Result<()> {
        let (files_removed, directories_removed, bytes_freed) = Self::measure_tree(cache_dir)?;
        if !dry_run {
            let remove_error =
                || format!("Failed to remove cache directory {}", cache_dir.display());
            fs::remove_dir_all(cache_dir).with_context(remove_error)?;
        }
        summary.files_removed += files_removed;
        summary.dirs_removed += directories_removed;
        summary.bytes_freed += bytes_freed;
        Ok(())
    }

    /// removes only regenerable build files inside `cache_dir`, preserving `tests/` and `profiles/`.
    fn clean_build(cache_dir: &Path, dry_run: bool, summary: &mut CleanSummary) -> Result<()> {
        let read_error = || format!("Failed to read cache directory {}", cache_dir.display());
        let entries = fs::read_dir(cache_dir).with_context(read_error)?;
        for entry in entries {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let name_text = name.to_string_lossy();
            if !Self::is_artifact(&name_text) {
                continue;
            }
            let size = Self::entry_size(&entry.path())?;
            if !dry_run {
                let path = entry.path();
                let remove_error = || format!("Failed to remove artifact {}", path.display());
                fs::remove_file(&path).with_context(remove_error)?;
            }
            summary.files_removed += 1;
            summary.bytes_freed += size;
        }
        Ok(())
    }

    /// returns `true` when `file_name` matches a regenerable build or helper artifact in `.argo`.
    fn is_artifact(file_name: &str) -> bool {
        file_name.ends_with(".out")
            || file_name.ends_with(".errors")
            || file_name.ends_with(".meta.json")
            || file_name.ends_with(".s")
            || file_name == "tracer.py"
            || file_name == "profiler.py"
    }

    /// recursively counts files, directories, and bytes beneath a directory, including the directory itself.
    fn measure_tree(directory: &Path) -> Result<(usize, usize, u64)> {
        let mut file_count = 0usize;
        let mut directory_count = 1usize;
        let mut total_bytes = 0u64;

        let read_error = || format!("Failed to read directory {}", directory.display());
        let entries = fs::read_dir(directory).with_context(read_error)?;
        for entry in entries {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                let (nested_files, nested_directories, nested_bytes) =
                    Self::measure_tree(&entry.path())?;
                file_count += nested_files;
                directory_count += nested_directories;
                total_bytes += nested_bytes;
            } else {
                file_count += 1;
                total_bytes += Self::entry_size(&entry.path())?;
            }
        }

        Ok((file_count, directory_count, total_bytes))
    }

    /// returns the byte length of `path` using symlink metadata without following links.
    fn entry_size(path: &Path) -> Result<u64> {
        Self::metadata_size(fs::symlink_metadata(path), path)
    }

    /// returns metadata size, treats only missing paths as empty, and preserves other failures.
    fn metadata_size(metadata_result: std::io::Result<fs::Metadata>, path: &Path) -> Result<u64> {
        match metadata_result {
            Ok(metadata) => Ok(metadata.len()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
            Err(error) => {
                let error_message = format!("Failed to inspect cleanup entry {}", path.display());
                Err(error).context(error_message)
            }
        }
    }
}

/// tests cleanup metadata failures and cache accounting.
#[cfg(test)]
mod tests {
    use super::Cleaner;
    use std::path::Path;

    /// a metadata failure other than a missing file retains its error context.
    #[test]
    fn metadata_failure() {
        let path = Path::new("restricted-file");
        let metadata_result = Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "access denied",
        ));

        let error = Cleaner::metadata_size(metadata_result, path)
            .expect_err("permission failures should not become a zero-byte result");

        assert!(error.to_string().contains("cleanup entry"));
        assert_eq!(
            error
                .downcast_ref::<std::io::Error>()
                .expect("the original io error should be preserved")
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }
}
