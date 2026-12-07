use crate::utils::paths::PathUtilities;
use crate::utils::ui::Ui;
use anyhow::{Context, Result, bail};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Filename of the user configuration file inside the platform config directory.
const CONFIG_FILE: &str = "Config.toml";

/// Top-level Argonaut user configuration loaded from `Config.toml`.
#[derive(Deserialize, Serialize, Default, Debug, Clone, PartialEq, Eq)]
pub struct Configuration {
    /// Settings governing problem scaffolding via `argo new` and `argo listen`.
    #[serde(default)]
    pub scaffold: ScaffoldConfig,
    /// Settings governing C++ compilation, include paths, and logging.
    #[serde(default)]
    pub build: BuildConfig,
}

/// Configuration options for problem workspace scaffolding.
#[derive(Deserialize, Serialize, Default, Debug, Clone, PartialEq, Eq)]
pub struct ScaffoldConfig {
    /// Optional filesystem path to a C++ template file copied into new solutions.
    pub template_path: Option<String>,
    /// Default to short problem codes rather than full problem titles when listening.
    pub short_name: bool,
}

/// Configuration options for C++ compilation and build diagnostics.
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq)]
pub struct BuildConfig {
    /// Extra include directories automatically passed to the compiler via `-I`.
    #[serde(default)]
    pub include_dirs: Vec<String>,
    /// Default C++ compiler command (e.g. `g++` or `clang++`).
    #[serde(default = "default_compiler")]
    pub compiler: String,
    /// Default C++ language standard year (e.g. `17`, `20`, `23`).
    #[serde(default = "default_std")]
    pub std: u32,
    /// Persist compiler warnings and errors to `.argo/<stem>.errors` when enabled.
    #[serde(default)]
    pub log_file: bool,
    /// Enable precompiled header (`<bits/stdc++.h>`) caching during builds.
    #[serde(default)]
    pub pch: bool,
}

/// Returns the default C++ compiler command (`g++`).
fn default_compiler() -> String {
    String::from("g++")
}

/// Returns the default C++ language standard (`20`).
fn default_std() -> u32 {
    20u32
}

/// Resolves the `Config.toml` path inside `project_dirs`.
fn default_path(project_dirs: ProjectDirs) -> PathBuf {
    project_dirs.config_dir().join(CONFIG_FILE)
}

impl Default for BuildConfig {
    /// Constructs default build settings (`g++`, C++20, no extra include dirs, no log file, no PCH).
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
    /// Loads `Config.toml` from the platform config directory, returning defaults if absent.
    pub fn load() -> Result<Self> {
        let config_file = ConfigManager::config_path()?;

        if !config_file.exists() {
            return Self::ok_default();
        }

        let contents = match fs::read_to_string(&config_file) {
            Ok(contents) => contents,
            Err(error) => {
                let err_msg = format!(
                    "Failed to read configuration file {}",
                    config_file.display()
                );
                return Err(error).context(err_msg);
            }
        };

        let configuration: Configuration = match toml::from_str(&contents) {
            Ok(configuration) => configuration,
            Err(error) => {
                let err_msg = format!(
                    "Failed to parse configuration file {}",
                    config_file.display()
                );
                return Err(error).context(err_msg);
            }
        };

        Ok(configuration)
    }

    /// Returns `Ok(Configuration::default())`.
    fn ok_default() -> Result<Self> {
        Ok(Self::default())
    }
}

/// Service for locating, initializing, and inspecting `Config.toml`.
pub struct ConfigManager;

impl ConfigManager {
    /// Resolves the full path to the active `Config.toml` file.
    pub fn config_path() -> Result<PathBuf> {
        let project_dirs = match PathUtilities::project_dirs() {
            Some(directories) => directories,
            None => bail!("Could not resolve configuration directory"),
        };

        Ok(default_path(project_dirs))
    }

    /// Writes a default pretty-printed `Config.toml` at `path`, guarding overwrites unless `force` is set.
    pub fn init_at(path: &Path, force: bool) -> Result<bool> {
        if path.exists() && !force {
            bail!(
                "Configuration file already exists at {}. Pass --force to overwrite.",
                path.display()
            );
        }

        if let Some(parent) = path.parent() {
            let dir_err = || {
                format!(
                    "Failed to create configuration directory {}",
                    parent.display()
                )
            };
            fs::create_dir_all(parent).with_context(dir_err)?;
        }

        let default_toml = toml::to_string_pretty(&Configuration::default())
            .context("Failed to serialize default configuration")?;
        let write_err = || format!("Failed to write configuration file {}", path.display());
        fs::write(path, default_toml).with_context(write_err)?;

        Ok(true)
    }

    /// Executes `argo config` subcommand actions (`--init`, `--path`, and `--show`).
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
