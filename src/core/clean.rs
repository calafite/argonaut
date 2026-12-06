use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

/// Name of the Argonaut local cache directory.
const CACHE_DIR_NAME: &str = ".argo";

/// Directory names skipped during recursive cache discovery.
const SKIPPED_DIRS: [&str; 2] = [".git", "target"];

/// Options controlling how `.argo` cache cleanup discovers and removes artifacts.
#[derive(Debug, Clone, Copy, Default)]
pub struct CleanOptions {
    /// Remove entire `.argo` directories including saved tests and profiles.
    pub all: bool,
    /// Recursively scan nested subdirectories instead of only the root and immediate children.
    pub recursive: bool,
    /// Report matching caches and reclaimable size without modifying the filesystem.
    pub dry_run: bool,
}

/// Aggregated statistics produced by a cache cleanup pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CleanSummary {
    /// Number of `.argo` cache directories inspected.
    pub caches_visited: usize,
    /// Number of files deleted or marked for deletion.
    pub files_removed: usize,
    /// Number of directories deleted or marked for deletion.
    pub dirs_removed: usize,
    /// Total file size in bytes freed or reclaimable.
    pub bytes_freed: u64,
}

/// Service responsible for cleaning regenerable artifacts and `.argo` caches.
pub struct Cleaner;

impl Cleaner {
    /// Cleans `.argo` caches under `root` according to `options` and returns summary statistics.
    pub fn clean_dir(root: &Path, options: CleanOptions) -> Result<CleanSummary> {
        let caches = Self::discover_caches(root, options.recursive)?;
        let mut summary = CleanSummary::default();

        for cache_dir in caches {
            summary.caches_visited += 1;
            if options.all {
                Self::clean_entire_cache(&cache_dir, options.dry_run, &mut summary)?;
            } else {
                Self::clean_build_artifacts(&cache_dir, options.dry_run, &mut summary)?;
            }
        }

        Ok(summary)
    }

    /// Executes cache cleanup from the current working directory and prints a UI summary.
    pub fn execute_clean(all: bool, recursive: bool, dry_run: bool) -> Result<()> {
        let cwd = std::env::current_dir().context("Failed to resolve current working directory")?;
        let options = CleanOptions {
            all,
            recursive,
            dry_run,
        };
        let summary = Self::clean_dir(&cwd, options)?;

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
        Ui::meta("Size", Self::format_bytes(summary.bytes_freed));

        if dry_run {
            Ui::info("Dry run only; no files or directories were removed.");
        } else if summary.files_removed == 0 && summary.dirs_removed == 0 {
            Ui::ok("Caches are already clean.");
        } else {
            Ui::ok("Cleanup complete.");
        }

        Ok(())
    }

    /// Discovers `.argo` directories under `root`, optionally recursing into nested trees.
    fn discover_caches(root: &Path, recursive: bool) -> Result<Vec<PathBuf>> {
        let mut caches = Vec::new();
        if !root.is_dir() {
            return Ok(caches);
        }

        if recursive {
            Self::walk_recursive(root, &mut caches)?;
        } else {
            let root_cache = root.join(CACHE_DIR_NAME);
            if root_cache.is_dir() {
                caches.push(root_cache);
            }
            for entry in fs::read_dir(root)
                .with_context(|| format!("Failed to read directory {}", root.display()))?
            {
                let entry = entry?;
                let file_type = entry.file_type()?;
                if !file_type.is_dir() {
                    continue;
                }
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if name_str == CACHE_DIR_NAME || SKIPPED_DIRS.contains(&name_str.as_ref()) {
                    continue;
                }
                let child_cache = entry.path().join(CACHE_DIR_NAME);
                if child_cache.is_dir() {
                    caches.push(child_cache);
                }
            }
        }

        caches.sort();
        Ok(caches)
    }

    /// Recursively traverses `dir` to locate `.argo` caches while skipping `.git` and `target`.
    fn walk_recursive(dir: &Path, caches: &mut Vec<PathBuf>) -> Result<()> {
        for entry in fs::read_dir(dir)
            .with_context(|| format!("Failed to read directory {}", dir.display()))?
        {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if !file_type.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str == CACHE_DIR_NAME {
                caches.push(entry.path());
                continue;
            }
            if SKIPPED_DIRS.contains(&name_str.as_ref()) {
                continue;
            }
            Self::walk_recursive(&entry.path(), caches)?;
        }
        Ok(())
    }

    /// Measures and optionally deletes an entire `.argo` cache directory.
    fn clean_entire_cache(
        cache_dir: &Path,
        dry_run: bool,
        summary: &mut CleanSummary,
    ) -> Result<()> {
        let (files, dirs, bytes) = Self::measure_tree(cache_dir)?;
        if !dry_run {
            fs::remove_dir_all(cache_dir).with_context(|| {
                format!("Failed to remove cache directory {}", cache_dir.display())
            })?;
        }
        summary.files_removed += files;
        summary.dirs_removed += dirs;
        summary.bytes_freed += bytes;
        Ok(())
    }

    /// Removes only regenerable build files inside `cache_dir`, preserving `tests/` and `profiles/`.
    fn clean_build_artifacts(
        cache_dir: &Path,
        dry_run: bool,
        summary: &mut CleanSummary,
    ) -> Result<()> {
        for entry in fs::read_dir(cache_dir)
            .with_context(|| format!("Failed to read cache directory {}", cache_dir.display()))?
        {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if !Self::is_regenerable_artifact(&name_str) {
                continue;
            }
            let size = Self::entry_byte_size(&entry.path());
            if !dry_run {
                fs::remove_file(entry.path()).with_context(|| {
                    format!("Failed to remove artifact {}", entry.path().display())
                })?;
            }
            summary.files_removed += 1;
            summary.bytes_freed += size;
        }
        Ok(())
    }

    /// Returns `true` when `file_name` matches a regenerable build or helper artifact in `.argo`.
    fn is_regenerable_artifact(file_name: &str) -> bool {
        file_name.ends_with(".out")
            || file_name.ends_with(".errors")
            || file_name.ends_with(".meta.json")
            || file_name.ends_with(".s")
            || file_name == "tracer.py"
            || file_name == "profiler.py"
    }

    /// Recursively counts `(files, dirs, bytes)` rooted at `dir`, including `dir` itself.
    fn measure_tree(dir: &Path) -> Result<(usize, usize, u64)> {
        let mut files = 0usize;
        let mut dirs = 1usize;
        let mut bytes = 0u64;

        for entry in fs::read_dir(dir)
            .with_context(|| format!("Failed to read directory {}", dir.display()))?
        {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                let (sub_files, sub_dirs, sub_bytes) = Self::measure_tree(&entry.path())?;
                files += sub_files;
                dirs += sub_dirs;
                bytes += sub_bytes;
            } else {
                files += 1;
                bytes += Self::entry_byte_size(&entry.path());
            }
        }

        Ok((files, dirs, bytes))
    }

    /// Returns the byte length of `path` using symlink metadata without following links.
    fn entry_byte_size(path: &Path) -> u64 {
        match fs::symlink_metadata(path) {
            Ok(meta) => meta.len(),
            Err(_) => 0,
        }
    }

    /// Formats a byte count into a human-readable `B`, `KB`, or `MB` string.
    fn format_bytes(bytes: u64) -> String {
        const KB: u64 = 1024;
        const MB: u64 = 1024 * 1024;

        if bytes >= MB {
            format!("{:.2} MB", bytes as f64 / MB as f64)
        } else if bytes >= KB {
            format!("{:.2} KB", bytes as f64 / KB as f64)
        } else {
            format!("{} B", bytes)
        }
    }
}
