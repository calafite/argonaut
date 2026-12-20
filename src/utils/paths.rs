// author: Walter Linhares
// created: 2026-06-21
// modified: 2026-12-19
use crate::config::settings::Configuration;
use anyhow::{Context, Result};
use directories::{BaseDirs, ProjectDirs};
use std::path::{Path, PathBuf};

/// resolves workspace and `.argo` cache paths for a problem or source file.
pub struct ProjectLayout {
    /// root directory containing the source files and `.argo` cache.
    pub root: PathBuf,
}

impl ProjectLayout {
    /// name of the hidden cache directory stored inside `root`.
    const CACHE_DIR: &'static str = ".argo";

    /// creates a layout rooted at `root`.
    pub fn new<P: Into<PathBuf>>(root: P) -> Self {
        Self { root: root.into() }
    }

    /// derives a layout from the parent directory of `file`, defaulting to `.`.
    pub fn from_source(file: &Path) -> Self {
        let root = file.parent().unwrap_or_else(|| Path::new("."));
        Self::new(root)
    }

    /// derives a layout from a compiled binary path inside `<root>/.argo/<stem>.out`.
    pub fn from_binary(binary: &Path) -> Self {
        let root = binary
            .parent()
            .and_then(|path| path.parent())
            .unwrap_or_else(|| Path::new("."));
        Self::new(root)
    }

    /// returns the workspace root directory.
    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    /// returns the `.argo` cache directory under `root`.
    pub fn cache_dir(&self) -> PathBuf {
        self.root.join(Self::CACHE_DIR)
    }

    /// returns the expected C++ source file path for `stem`.
    pub fn source_file(&self, stem: &str) -> PathBuf {
        self.root.join(format!("{}.cpp", stem))
    }

    /// returns the compiled binary path `.argo/<stem>.out`.
    pub fn binary(&self, stem: &str) -> PathBuf {
        self.cache_dir().join(format!("{}.out", stem))
    }

    /// returns the build metadata path `.argo/<stem>.meta.json`.
    pub fn build_meta(&self, stem: &str) -> PathBuf {
        self.cache_dir().join(format!("{}.meta.json", stem))
    }

    /// returns the workspace assembly path `<stem>.s`.
    pub fn assembly_local(&self, stem: &str) -> PathBuf {
        self.root.join(format!("{}.s", stem))
    }

    /// returns the cached assembly path `.argo/<stem>.s`.
    pub fn assembly_cached(&self, stem: &str) -> PathBuf {
        self.cache_dir().join(format!("{}.s", stem))
    }

    /// returns the sample test directory `.argo/tests/<stem>`.
    pub fn tests_dir(&self, stem: &str) -> PathBuf {
        self.cache_dir().join("tests").join(stem)
    }

    /// returns the default custom input file path `input.txt`.
    pub fn default_input(&self) -> PathBuf {
        self.root.join("input.txt")
    }

    /// returns the compiler diagnostic log path `.argo/<stem>.errors`.
    pub fn error_log(&self, stem: &str) -> PathBuf {
        self.cache_dir().join(format!("{}.errors", stem))
    }

    /// returns the cached python tracer script path `.argo/tracer.py`.
    pub fn tracer_script(&self) -> PathBuf {
        self.cache_dir().join("tracer.py")
    }

    /// returns the cached python profiler script path `.argo/profiler.py`.
    pub fn profiler_script(&self) -> PathBuf {
        self.cache_dir().join("profiler.py")
    }

    /// returns the profile snapshot directory `.argo/profiles/<stem>`.
    pub fn profiles_dir(&self, stem: &str) -> PathBuf {
        self.cache_dir().join("profiles").join(stem)
    }

    /// returns the profile snapshot file path `.argo/profiles/<stem>/<name>.json`.
    pub fn profile_snapshot(&self, stem: &str, name: &str) -> PathBuf {
        self.profiles_dir(stem).join(format!("{name}.json"))
    }
}

/// provides cross-platform path expansion, include directory discovery, and config directory helpers.
pub struct PathUtilities;

impl PathUtilities {
    /// application qualifier passed to `ProjectDirs::from`.
    const QUALIFIER: &str = "";
    /// organization name passed to `ProjectDirs::from`.
    const ORGANIZATION: &str = "";
    /// application identifier passed to `ProjectDirs::from`.
    const APPLICATION: &str = "argo";

    /// expands a leading `~/` or `~\` prefix to the current user's home directory.
    pub fn expand_path(path: &str) -> PathBuf {
        if !path.starts_with("~/") && !path.starts_with("~\\") {
            return PathBuf::from(path);
        }

        match BaseDirs::new() {
            Some(base_dirs) => base_dirs.home_dir().join(&path[2..]),
            None => PathBuf::from(path),
        }
    }

    /// collects and deduplicates include search directories from config, CLI flags, environment variables, and local folders.
    pub fn include_dirs(
        cli_includes: &[String],
        config: &Configuration,
        file: &Path,
    ) -> Vec<PathBuf> {
        let mut include_dirs: Vec<_> = config
            .build
            .include_dirs
            .iter()
            .map(|path| Self::expand_path(path))
            .collect();

        for include_path in cli_includes {
            include_dirs.push(Self::expand_path(include_path));
        }

        for environment_variable in ["CPATH", "CPLUS_INCLUDE_PATH", "INCLUDE"] {
            Self::push_env(&mut include_dirs, environment_variable);
        }

        let absolute_file = file.canonicalize().unwrap_or_else(|_| file.to_path_buf());

        if let Some(parent) = absolute_file.parent() {
            let parent_include = parent.join("include");
            if parent_include.exists() {
                include_dirs.push(parent_include);
            }
            include_dirs.push(parent.to_path_buf());
        }

        if let Ok(working_directory) = std::env::current_dir() {
            let local_include = working_directory.join("include");
            if local_include.exists() {
                include_dirs.push(local_include);
            }
            include_dirs.push(working_directory);
        }

        let mut resolved = Vec::new();
        for directory in include_dirs {
            let canonical_directory = directory.canonicalize().unwrap_or(directory);
            if !resolved.contains(&canonical_directory) {
                resolved.push(canonical_directory);
            }
        }

        resolved
    }

    /// appends expanded include paths parsed from environment variable `environment_variable` into `include_dirs`.
    fn push_env(include_dirs: &mut Vec<PathBuf>, environment_variable: &str) {
        let value = match std::env::var(environment_variable) {
            Ok(value) => value,
            Err(_) => return,
        };
        for path in std::env::split_paths(&value) {
            include_dirs.push(Self::expand_path(&path.to_string_lossy()));
        }
    }

    /// creates the central configuration directory tree at `path`.
    pub fn create_config(path: &PathBuf) -> Result<()> {
        let error_message = format!(
            "Failed to create central configuration directory at {}",
            path.display()
        );
        std::fs::create_dir_all(path).context(error_message)
    }

    /// returns platform-specific standard directories for `argo`.
    pub fn project_dirs() -> Option<ProjectDirs> {
        ProjectDirs::from(Self::QUALIFIER, Self::ORGANIZATION, Self::APPLICATION)
    }

    /// returns the parent directory of `file`, falling back to `.` when absent.
    pub fn parent_dir(file: &Path) -> &Path {
        match file.parent() {
            Some(parent) => parent,
            None => Path::new("."),
        }
    }
}

/// tests path expansion, layout generation, and configuration failures.
#[cfg(test)]
mod tests {
    use super::*;

    /// verifies `ProjectLayout::build_meta` places `<stem>.meta.json` under `.argo`.
    #[test]
    fn metadata_path() {
        let layout = ProjectLayout::new("/tmp/sample_problem");
        assert_eq!(
            layout.build_meta("solution"),
            PathBuf::from("/tmp/sample_problem/.argo/solution.meta.json")
        );
    }

    /// verifies `PathUtilities::expand_path` expands home-relative paths and leaves other paths untouched.
    #[test]
    fn expand_tilde() {
        let expanded = PathUtilities::expand_path("~/include/cp");
        if let Some(base_dirs) = BaseDirs::new() {
            assert_eq!(expanded, base_dirs.home_dir().join("include/cp"));
        }
        assert_eq!(
            PathUtilities::expand_path("/usr/local/include"),
            PathBuf::from("/usr/local/include")
        );
        assert_eq!(
            PathUtilities::expand_path("relative/include"),
            PathBuf::from("relative/include")
        );
    }
}

/// tests configuration path creation and error propagation.
#[cfg(test)]
mod config_tests {
    use super::PathUtilities;
    use crate::utils::temp::TempDir;
    use std::fs;

    /// configuration directory creation retains the underlying filesystem error.
    #[test]
    fn config_error() {
        let workspace = TempDir::create("config_path").expect("temporary directory should exist");
        let blocking_file = workspace.path().join("not-a-directory");
        fs::write(&blocking_file, b"file").expect("blocking file should be created");
        let config_path = blocking_file.join("config");

        let error = PathUtilities::create_config(&config_path)
            .expect_err("a file cannot be used as a parent directory");

        assert!(
            error
                .to_string()
                .contains("central configuration directory")
        );
        assert!(error.downcast_ref::<std::io::Error>().is_some());
    }
}
