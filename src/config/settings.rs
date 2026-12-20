// author: Walter Linhares
// created: 2026-06-05
// modified: 2026-12-20
use crate::bundler::{BundleStrategyKind, MinifyLevel};
use crate::utils::paths::PathUtilities;
use crate::utils::ui::Ui;
use anyhow::{Context, Result, bail};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// filename of the user configuration file inside the platform config directory.
const CONFIG_FILE: &str = "Config.toml";

/// top-level Argonaut user configuration loaded from `Config.toml`.
#[derive(Deserialize, Serialize, Default, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Configuration {
    /// settings governing problem scaffolding via `argo new` and `argo listen`.
    #[serde(default)]
    pub scaffold: ScaffoldConfig,
    /// settings governing C++ compilation, include paths, and logging.
    #[serde(default)]
    pub build: BuildConfig,
    /// settings governing header bundling and minification defaults.
    #[serde(default)]
    pub bundle: BundleConfig,
}

/// configuration options for `argo bundle` defaults.
#[derive(Deserialize, Serialize, Default, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BundleConfig {
    /// default header bundling strategy (`tree-sitter`, `clang`, `topological`, or `auto`).
    #[serde(default)]
    pub strategy: BundleStrategyKind,
    /// default value for `--strip-local` when the CLI flag is omitted.
    #[serde(default)]
    pub strip_local: bool,
    /// default minification profile (`standard` or `aggressive`).
    #[serde(default)]
    pub minify_level: MinifyLevel,
    /// optional compiler command override for `--strategy clang`.
    #[serde(default)]
    pub clang_compiler: Option<String>,
}

/// configuration options for problem workspace scaffolding.
#[derive(Deserialize, Serialize, Default, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ScaffoldConfig {
    /// optional filesystem path to a C++ template file copied into new solutions.
    pub template_path: Option<String>,
    /// default to short problem codes rather than full problem titles when listening.
    pub short_name: bool,
}

/// configuration options for C++ compilation and build diagnostics.
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BuildConfig {
    /// extra include directories automatically passed to the compiler via `-i`.
    #[serde(default)]
    pub include_dirs: Vec<String>,
    /// default C++ compiler command (e.g. `g++` or `clang++`).
    #[serde(default = "default_compiler")]
    pub compiler: String,
    /// default C++ language standard year (e.g. `17`, `20`, `23`).
    #[serde(default = "default_std")]
    pub std: u32,
    /// persist compiler warnings and errors to `.argo/<stem>.errors` when enabled.
    #[serde(default)]
    pub log_file: bool,
    /// enable precompiled header (`<bits/stdc++.h>`) caching during builds.
    #[serde(default)]
    pub pch: bool,
}

/// returns the default C++ compiler command (`g++`).
fn default_compiler() -> String {
    String::from("g++")
}

/// returns the default C++ language standard (`20`).
fn default_std() -> u32 {
    20u32
}

/// resolves the `Config.toml` path inside `project_dirs`.
fn default_path(project_dirs: ProjectDirs) -> PathBuf {
    project_dirs.config_dir().join(CONFIG_FILE)
}

impl Default for BuildConfig {
    /// constructs default build settings (`g++`, C++20, no extra include dirs, no log file, no PCH).
    fn default() -> Self {
        Self {
            include_dirs: Vec::new(),
            compiler: default_compiler(),
            std: default_std(),
            log_file: false,
            pch: false,
        }
    }
}

impl Configuration {
    /// loads `Config.toml` from the platform config directory, returning defaults if absent.
    pub fn load() -> Result<Self> {
        let config_file = ConfigManager::config_path()?;
        Self::load_at(&config_file)
    }

    /// loads settings from `path`, returning defaults only when the file is absent.
    fn load_at(path: &Path) -> Result<Self> {
        let contents = match fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => {
                let error_message = format!("Failed to read configuration file {}", path.display());
                return Err(error).context(error_message);
            }
        };

        let error_message = format!("Failed to parse configuration file {}", path.display());
        toml::from_str(&contents).context(error_message)
    }
}

/// service for locating, initializing, and inspecting `Config.toml`.
pub struct ConfigManager;

impl ConfigManager {
    /// resolves the full path to the active `Config.toml` file.
    pub fn config_path() -> Result<PathBuf> {
        let project_dirs = match PathUtilities::project_dirs() {
            Some(directories) => directories,
            None => bail!("Could not resolve configuration directory"),
        };

        Ok(default_path(project_dirs))
    }

    /// writes a default pretty-printed `Config.toml` at `path`, guarding overwrites unless `force` is set.
    pub fn init_at(path: &Path, force: bool) -> Result<bool> {
        if path.exists() && !force {
            bail!(
                "Configuration file already exists at {}. Pass --force to overwrite.",
                path.display()
            );
        }

        if let Some(parent) = path.parent() {
            let directory_error = || {
                format!(
                    "Failed to create configuration directory {}",
                    parent.display()
                )
            };
            fs::create_dir_all(parent).with_context(directory_error)?;
        }

        let default_toml = toml::to_string_pretty(&Configuration::default())
            .context("Failed to serialize default configuration")?;
        let write_error = || format!("Failed to write configuration file {}", path.display());
        fs::write(path, default_toml).with_context(write_error)?;

        Ok(true)
    }

    /// executes `argo config` subcommand actions (`--init`, `--path`, and `--show`).
    pub fn execute_config(init: bool, path: bool, show: bool, force: bool) -> Result<()> {
        let config_file = Self::config_path()?;

        if init {
            Self::init_at(&config_file, force)?;
            Ui::section("Configuration");
            Ui::ok(format!(
                "Initialized default configuration at {}",
                config_file.display()
            ));
        }

        if path {
            println!("{}", config_file.display());
        }

        let should_show = show || (!init && !path);
        if should_show {
            let config = Configuration::load()?;
            let rendered = toml::to_string_pretty(&config)
                .context("Failed to serialize active configuration")?;

            Ui::section("Active Configuration");
            Ui::meta("Path", config_file.display());
            if !config_file.exists() {
                Ui::info("Config.toml does not exist yet; showing built-in defaults.");
            }
            println!("\n{}", rendered.trim_end());
        }

        Ok(())
    }
}

/// tests configuration deserialization, defaults, and failure handling.
#[cfg(test)]
mod tests {
    use super::{BuildConfig, BundleConfig, Configuration};
    use crate::bundler::{BundleStrategyKind, MinifyLevel};
    use crate::utils::temp::TempDir;

    /// unknown root configuration keys are rejected.
    #[test]
    fn root_unknown() {
        let result = toml::from_str::<Configuration>("unexpected = true");
        assert!(result.is_err());
    }

    /// unknown build configuration keys are rejected.
    #[test]
    fn build_unknown() {
        let result = toml::from_str::<Configuration>("[build]\nunexpected = true");
        assert!(result.is_err());
    }

    /// unknown scaffold configuration keys are rejected.
    #[test]
    fn scaffold_unknown() {
        let result =
            toml::from_str::<Configuration>("[scaffold]\nshort_name = false\nunexpected = true");
        assert!(result.is_err());
    }

    /// unknown bundle configuration keys are rejected.
    #[test]
    fn bundle_unknown() {
        let result = toml::from_str::<Configuration>("[bundle]\nunexpected = true");
        assert!(result.is_err());
    }

    /// valid `[bundle]` configuration values and defaults parse cleanly.
    #[test]
    fn bundle_known() {
        let default_bundle = BundleConfig::default();
        assert_eq!(default_bundle.strategy, BundleStrategyKind::TreeSitter);
        assert!(!default_bundle.strip_local);
        assert_eq!(default_bundle.minify_level, MinifyLevel::Standard);
        assert_eq!(default_bundle.clang_compiler, None);

        let configuration = toml::from_str::<Configuration>(
            r#"[bundle]
strategy = "clang"
strip_local = true
minify_level = "aggressive"
clang_compiler = "clang++-18""#,
        )
        .expect("known bundle configuration keys should parse");

        assert_eq!(configuration.bundle.strategy, BundleStrategyKind::Clang);
        assert!(configuration.bundle.strip_local);
        assert_eq!(configuration.bundle.minify_level, MinifyLevel::Aggressive);
        assert_eq!(
            configuration.bundle.clang_compiler.as_deref(),
            Some("clang++-18")
        );
    }

    /// known configuration keys retain their defaults and parsed values.
    #[test]
    fn known_config() {
        let configuration = toml::from_str::<Configuration>(
            r#"[scaffold]
short_name = true

[build]
compiler = "clang++"
std = 23"#,
        )
        .expect("known configuration keys should parse");

        assert!(configuration.scaffold.short_name);
        assert_eq!(configuration.build.compiler, "clang++");
        assert_eq!(configuration.build.std, 23);
        assert_eq!(BuildConfig::default().std, 20);
    }

    /// missing configuration files produce default settings.
    #[test]
    fn missing_config() {
        let workspace =
            TempDir::create("config_missing").expect("temporary directory should exist");
        let config_path = workspace.path().join("Config.toml");

        let configuration =
            Configuration::load_at(&config_path).expect("missing configuration should default");

        assert_eq!(configuration, Configuration::default());
    }

    /// reading a directory as a configuration file returns an error.
    #[test]
    fn directory_read() {
        let workspace =
            TempDir::create("config_directory").expect("temporary directory should exist");

        let error = Configuration::load_at(workspace.path())
            .expect_err("directory reads should not return default settings");

        assert!(error.to_string().contains("configuration file"));
    }
}
