use crate::config::settings::Configuration;
use anyhow::Result;
use directories::{BaseDirs, ProjectDirs};
use std::path::{Path, PathBuf};

/// Resolves workspace and `.argo` cache paths for a problem or source file.
pub struct ProjectLayout {
    /// Root directory containing the source files and `.argo` cache.
    pub root: PathBuf,
}

impl ProjectLayout {
    /// Name of the hidden cache directory stored inside `root`.
    const CACHE_DIR: &'static str = ".argo";

    /// Creates a layout rooted at `root`.
    pub fn new<P: Into<PathBuf>>(root: P) -> Self {
        Self { root: root.into() }
    }

    /// Derives a layout from the parent directory of `file`, defaulting to `.`.
    pub fn from_source_file(file: &Path) -> Self {
        let root = file.parent().unwrap_or_else(|| Path::new("."));
        Self::new(root)
    }

    /// Derives a layout from a compiled binary path inside `<root>/.argo/<stem>.out`.
    pub fn from_binary(binary: &Path) -> Self {
        let root = binary
            .parent()
            .and_then(|path| path.parent())
            .unwrap_or_else(|| Path::new("."));
        Self::new(root)
    }

    /// Returns the workspace root directory.
    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    /// Returns the `.argo` cache directory under `root`.
    pub fn cache_dir(&self) -> PathBuf {
        self.root.join(Self::CACHE_DIR)
    }

    /// Returns the expected C++ source file path for `stem`.
    pub fn source_file(&self, stem: &str) -> PathBuf {
        self.root.join(format!("{}.cpp", stem))
    }

    /// Returns the compiled binary path `.argo/<stem>.out`.
    pub fn binary(&self, stem: &str) -> PathBuf {
        self.cache_dir().join(format!("{}.out", stem))
    }

    /// Returns the build metadata path `.argo/<stem>.meta.json`.
    pub fn build_meta(&self, stem: &str) -> PathBuf {
        self.cache_dir().join(format!("{}.meta.json", stem))
    }

    /// Returns the workspace assembly path `<stem>.s`.
    pub fn assembly_local(&self, stem: &str) -> PathBuf {
        self.root.join(format!("{}.s", stem))
    }

    /// Returns the cached assembly path `.argo/<stem>.s`.
    pub fn assembly_cached(&self, stem: &str) -> PathBuf {
        self.cache_dir().join(format!("{}.s", stem))
    }

    /// Returns the sample test directory `.argo/tests/<stem>`.
    pub fn tests_dir(&self, stem: &str) -> PathBuf {
        self.cache_dir().join("tests").join(stem)
    }

    /// Returns the default custom input file path `input.txt`.
    pub fn default_input(&self) -> PathBuf {
        self.root.join("input.txt")
    }

    /// Returns the compiler diagnostic log path `.argo/<stem>.errors`.
    pub fn error_log(&self, stem: &str) -> PathBuf {
        self.cache_dir().join(format!("{}.errors", stem))
    }

    /// Returns the cached Python tracer script path `.argo/tracer.py`.
    pub fn tracer_script(&self) -> PathBuf {
        self.cache_dir().join("tracer.py")
    }

    /// Returns the cached Python profiler script path `.argo/profiler.py`.
    pub fn profiler_script(&self) -> PathBuf {
        self.cache_dir().join("profiler.py")
    }

    /// Returns the profile snapshot directory `.argo/profiles/<stem>`.
    pub fn profiles_dir(&self, stem: &str) -> PathBuf {
        self.cache_dir().join("profiles").join(stem)
    }

    /// Returns the profile snapshot file path `.argo/profiles/<stem>/<name>.json`.
    pub fn profile_snapshot(&self, stem: &str, name: &str) -> PathBuf {
        self.profiles_dir(stem).join(format!("{name}.json"))
    }
}

/// Provides cross-platform path expansion, include directory discovery, and config directory helpers.
pub struct PathUtilities;

impl PathUtilities {
    /// Application qualifier passed to `ProjectDirs::from`.
    const QUALIFIER: &str = "";
    /// Organization name passed to `ProjectDirs::from`.
    const ORGANIZATION: &str = "";
    /// Application identifier passed to `ProjectDirs::from`.
    const APPLICATION: &str = "argo";

    /// Expands a leading `~/` or `~\` prefix to the current user's home directory.
    pub fn expand_path(path: &str) -> PathBuf {
        if !path.starts_with("~/") && !path.starts_with("~\\") {
            return PathBuf::from(path);
        }

        match BaseDirs::new() {
            Some(base_dirs) => base_dirs.home_dir().join(&path[2..]),
            None => PathBuf::from(path),
        }
    }

    /// Collects and deduplicates include search directories from config, CLI flags, environment variables, and local folders.
    pub fn get_include_dirs(
        cli_includes: &[String],
        config: &Configuration,
        file: &Path,
    ) -> Vec<PathBuf> {
        let mut dirs: Vec<_> = config
            .build
            .include_dirs
            .iter()
            .map(|p| Self::expand_path(p))
            .collect();

        for inc in cli_includes {
            dirs.push(Self::expand_path(inc));
        }

        for var in ["CPATH", "CPLUS_INCLUDE_PATH", "INCLUDE"] {
            Self::push_env_include_dirs(&mut dirs, var);
        }

        let abs_file = file.canonicalize().unwrap_or_else(|_| file.to_path_buf());

        if let Some(parent) = abs_file.parent() {
            let parent_include = parent.join("include");
            if parent_include.exists() {
                dirs.push(parent_include);
            }
            dirs.push(parent.to_path_buf());
        }

        if let Ok(cwd) = std::env::current_dir() {
            let cwd_include = cwd.join("include");
            if cwd_include.exists() {
                dirs.push(cwd_include);
            }
            dirs.push(cwd);
        }

        let mut resolved = Vec::new();
        for d in dirs {
            let canon = d.canonicalize().unwrap_or(d);
            if !resolved.contains(&canon) {
                resolved.push(canon);
            }
        }

        resolved
    }

    /// Appends expanded include paths parsed from environment variable `var` into `dirs`.
    fn push_env_include_dirs(dirs: &mut Vec<PathBuf>, var: &str) {
        let value = match std::env::var(var) {
            Ok(value) => value,
            Err(_) => return,
        };
        for path in std::env::split_paths(&value) {
            dirs.push(Self::expand_path(&path.to_string_lossy()));
        }
    }

    /// Creates the central configuration directory tree at `path`.
    pub fn create_config(path: &PathBuf) -> Result<()> {
        match std::fs::create_dir_all(path) {
            Ok(_) => Ok(()),
            Err(_) => Err(anyhow::anyhow!(
                "Failed to create central configuration directory."
            )),
        }
    }

    /// Returns platform-specific standard directories for `argo`.
    pub fn project_dirs() -> Option<ProjectDirs> {
        ProjectDirs::from(Self::QUALIFIER, Self::ORGANIZATION, Self::APPLICATION)
    }

    /// Returns the parent directory of `file`, falling back to `.` when absent.
    pub fn parent_or_default(file: &Path) -> &Path {
        match file.parent() {
            Some(parent) => parent,
            None => Path::new("."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies `ProjectLayout::build_meta` places `<stem>.meta.json` under `.argo`.
    #[test]
    fn build_meta_uses_cache_dir_and_meta_json_extension() {
        let layout = ProjectLayout::new("/tmp/sample_problem");
        assert_eq!(
            layout.build_meta("solution"),
            PathBuf::from("/tmp/sample_problem/.argo/solution.meta.json")
        );
    }

    /// Verifies `PathUtilities::expand_path` expands home-relative paths and leaves other paths untouched.
    #[test]
    fn expand_path_handles_tilde_and_regular_paths() {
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
