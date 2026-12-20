// author: Walter Linhares
// created: 2026-06-05
// modified: 2026-12-19
use crate::config::settings::Configuration;
use crate::parser::payload::ProblemPayload;
use crate::utils::{paths::PathUtilities, ui::Ui};
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

/// creates C++ problem workspaces and solution source files.
pub struct Scaffold;

impl Scaffold {
    /// empty header string used when scaffolding without parsed problem metadata.
    const EMPTY: &str = "";

    /// validates that a problem or workspace name is safe for directory and file creation.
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
        if name.chars().any(|character| character.is_control()) {
            anyhow::bail!("Invalid problem name: control characters are not allowed.");
        }
        if !name.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '-'
        }) {
            anyhow::bail!(
                "Invalid problem name '{}': only ASCII alphanumeric characters, '_', and '-' are allowed.",
                name
            );
        }
        Ok(())
    }

    /// prints the scaffold section header and creates a new solution workspace.
    pub fn execute_new(name: &str, force: bool, config: &Configuration) -> Result<()> {
        Ui::section("Project Scaffold");
        Self::create(name, force, config)
    }

    /// validates `name`, creates its directory, and writes `<name>.cpp` if absent or forced.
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

    /// creates a parsed problem workspace in the current working directory.
    /// reports whether a new source file was written.
    pub fn from_parsed(
        name: &str,
        payload: &ProblemPayload,
        config: &Configuration,
    ) -> Result<bool> {
        let current = std::env::current_dir().context("Failed to determine current directory")?;
        Self::parsed_dir(&current, name, payload, config)
    }

    /// creates a parsed problem workspace inside its named directory.
    /// reports whether a new source file was written.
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

    /// creates the `<cwd>/<name>` workspace directory and returns `<cwd>/<name>/<name>.cpp`.
    fn prepare_target(name: &str) -> Result<PathBuf> {
        let current = std::env::current_dir().context("Failed to determine current directory")?;
        Self::target_dir(&current, name)
    }

    /// creates the `<base_dir>/<name>` workspace directory and returns
    /// `<base_dir>/<name>/<name>.cpp`.
    fn target_dir(base_dir: &Path, name: &str) -> Result<PathBuf> {
        let directory = base_dir.join(name);

        if !directory.exists() {
            let directory_error =
                || format!("Failed to create directory layout: {}", directory.display());
            fs::create_dir_all(&directory).with_context(directory_error)?;
        }

        let source_path = directory.join(name).with_extension("cpp");
        Ok(source_path)
    }

    /// combines `header` with the optional template file and writes the resulting source to `target`.
    fn build_write(target: &Path, header: &str, template: Option<PathBuf>) -> Result<()> {
        let mut content = header.to_string();
        let mut used_template = false;

        if let Some(ref path) = template {
            if path.exists() {
                let read_error = || format!("Failed to read template from: {}", path.display());
                let data = fs::read_to_string(path).with_context(read_error)?;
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

        let write_error = || format!("Failed to write source file: {}", target.display());
        fs::write(target, content).with_context(write_error)?;

        if used_template {
            Ui::ok(format!("created {} (from template)", target.display()));
        } else {
            Ui::ok(format!("created {}", target.display()));
        }

        Ok(())
    }

    /// resolves and expands the configured template path, if any.
    fn get_template(config: &Configuration) -> Option<PathBuf> {
        config
            .scaffold
            .template_path
            .as_ref()
            .map(|path| PathUtilities::expand_path(path))
    }
}
