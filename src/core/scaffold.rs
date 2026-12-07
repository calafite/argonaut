use crate::config::settings::Configuration;
use crate::parser::payload::ProblemPayload;
use crate::utils::{paths::PathUtilities, ui::Ui};
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

/// Scaffolds C++ problem workspaces and solution source files.
pub struct Scaffold;

impl Scaffold {
    /// Empty header string used when scaffolding without parsed problem metadata.
    const EMPTY: &str = "";

    /// Validates that a problem or workspace name is safe for directory and file creation.
    pub fn validate_name(name: &str) -> Result<()> {
        if name.trim().is_empty() {
            anyhow::bail!("Problem name cannot be empty or whitespace-only.");
        }
        if name == "." || name == ".." {
            anyhow::bail!(
                "Invalid problem name '{}': relative path segments are not allowed.",
                name
            );
        }
        if name.contains('/') || name.contains('\\') {
            anyhow::bail!(
                "Invalid problem name '{}': path separators ('/' or '\\') are not allowed.",
                name
            );
        }
        if name.starts_with('-') {
            anyhow::bail!(
                "Invalid problem name '{}': leading '-' is not allowed.",
                name
            );
        }
        if name.chars().any(|ch| ch.is_control()) {
            anyhow::bail!("Invalid problem name: control characters are not allowed.");
        }
        if !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
        {
            anyhow::bail!(
                "Invalid problem name '{}': only ASCII alphanumeric characters, '_', and '-' are allowed.",
                name
            );
        }
        Ok(())
    }

    /// Prints the scaffold section header and creates a new solution workspace.
    pub fn execute_new(name: &str, force: bool, config: &Configuration) -> Result<()> {
        Ui::section("Project Scaffold");
        Self::create(name, force, config)
    }

    /// Validates `name`, creates its directory, and writes `<name>.cpp` if absent or forced.
    pub fn create(name: &str, force: bool, config: &Configuration) -> Result<()> {
        Self::validate_name(name)?;
        let target = Self::prepare_target(name)?;
        if target.exists() && !force {
            anyhow::bail!(
                "Target file '{}' already exists. Pass --force to overwrite it.",
                target.display()
            );
        }
        let template = Self::get_template(config);
        Self::build_write(&target, Self::EMPTY, template)
    }

    /// Scaffolds a parsed problem workspace in the current working directory and returns `true`
    /// if a new `.cpp` file was written.
    pub fn from_parsed(
        name: &str,
        payload: &ProblemPayload,
        config: &Configuration,
    ) -> Result<bool> {
        let current = std::env::current_dir().context("Failed to determine current directory")?;
        Self::parsed_dir(&current, name, payload, config)
    }

    /// Scaffolds a parsed problem workspace inside `<base_dir>/<name>/<name>.cpp` and returns
    /// `true` if a new `.cpp` file was written.
    pub fn parsed_dir(
        base_dir: &Path,
        name: &str,
        payload: &ProblemPayload,
        config: &Configuration,
    ) -> Result<bool> {
        Self::validate_name(name)?;
        let target = Self::target_dir(base_dir, name)?;
        if target.exists() {
            Ui::warn(format!(
                "Existing source file preserved at {} (not overwritten)",
                target.display()
            ));
            return Ok(false);
        }

        let template = Self::get_template(config);

        let header = format!(
            "/**\n * Problem: {}\n * Group: {}\n * URL: {}\n * Time Limit: {} ms\n * Memory Limit: {} MB\n */\n\n",
            payload.name, payload.group, payload.url, payload.time_limit, payload.memory_limit
        );

        Self::build_write(&target, &header, template)?;
        Ok(true)
    }

    /// Creates the `<cwd>/<name>` workspace directory and returns `<cwd>/<name>/<name>.cpp`.
    fn prepare_target(name: &str) -> Result<PathBuf> {
        let current = std::env::current_dir().context("Failed to determine current directory")?;
        Self::target_dir(&current, name)
    }

    /// Creates the `<base_dir>/<name>` workspace directory and returns
    /// `<base_dir>/<name>/<name>.cpp`.
    fn target_dir(base_dir: &Path, name: &str) -> Result<PathBuf> {
        let directory = base_dir.join(name);

        if !directory.exists() {
            let dir_err = || format!("Failed to create directory layout: {}", directory.display());
            fs::create_dir_all(&directory).with_context(dir_err)?;
        }

        let result = directory.join(name).with_extension("cpp");
        Ok(result)
    }

    /// Combines `header` with the optional template file and writes the resulting source to `target`.
    fn build_write(target: &Path, header: &str, template: Option<PathBuf>) -> Result<()> {
        let mut content = header.to_string();
        let mut used_template = false;

        if let Some(ref path) = template {
            if path.exists() {
                let read_err = || format!("Failed to read template from: {}", path.display());
                let data = fs::read_to_string(path).with_context(read_err)?;
                content.push_str(&data);
                used_template = true;
            } else {
                Ui::warn(format!("template not found at: {}", path.display()));
            }
        }

        if !used_template {
            if template.is_none() {
                Ui::warn("no template configured, creating empty file.");
            } else {
                Ui::warn("creating empty file instead");
            }
        }

        let write_err = || format!("Failed to write source file: {}", target.display());
        fs::write(target, content).with_context(write_err)?;

        if used_template {
            Ui::ok(format!("created {} (from template)", target.display()));
        } else {
            Ui::ok(format!("created {}", target.display()));
        }

        Ok(())
    }

    /// Resolves and expands the configured template path, if any.
    fn get_template(config: &Configuration) -> Option<PathBuf> {
        config
            .scaffold
            .template_path
            .as_ref()
            .map(|path| PathUtilities::expand_path(path))
    }
}
