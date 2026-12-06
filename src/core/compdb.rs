use crate::config::settings::Configuration;
use crate::core::compiler::Compiler;
use crate::utils::paths::PathUtilities;
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

/// Directory names excluded while recursively scanning for C++ translation units.
const SKIPPED_DIRS: [&str; 3] = [".git", ".argo", "target"];

/// Single entry in a Clang JSON compilation database (`compile_commands.json`).
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct CompileCommandEntry {
    /// Working directory from which the compiler invocation is issued.
    pub directory: String,
    /// Path to the C++ source translation unit.
    pub file: String,
    /// Full compiler argument list used to parse and analyze `file`.
    pub arguments: Vec<String>,
}

/// Service for generating Clang `compile_commands.json` databases for Argonaut workspaces.
pub struct CompDb;

impl CompDb {
    /// Recursively discovers `.cpp` files under `root`, writes `compile_commands.json`, and returns all entries.
    pub fn generate(
        root: &Path,
        out_path: Option<&Path>,
        config: &Configuration,
    ) -> Result<Vec<CompileCommandEntry>> {
        if !root.is_dir() {
            anyhow::bail!(
                "Invalid directory: '{}' does not exist or is not a directory",
                root.display()
            );
        }

        let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let directory = canonical_root.to_string_lossy().into_owned();
        let compiler_tokens = Self::compiler_tokens(&config.build.compiler)?;

        let mut sources = Vec::new();
        Self::collect_cpp_files(&canonical_root, &mut sources)?;
        sources.sort();

        let entries: Vec<CompileCommandEntry> = sources
            .into_iter()
            .map(|file| Self::build_entry(&directory, &file, &compiler_tokens, config))
            .collect();

        let destination = Self::resolve_output_path(root, out_path);
        Self::write_database(&destination, &entries)?;

        Ok(entries)
    }

    /// Generates `compile_commands.json` for `dir` (defaulting to `.`) and prints a UI summary.
    pub fn execute_compdb(
        dir: Option<&Path>,
        out: Option<&Path>,
        config: &Configuration,
    ) -> Result<()> {
        let root = match dir {
            Some(path) => path.to_path_buf(),
            None => {
                std::env::current_dir().context("Failed to resolve current working directory")?
            }
        };

        let destination = Self::resolve_output_path(&root, out);
        let entries = Self::generate(&root, out, config)?;

        Ui::section("Compilation Database");
        Ui::meta("root", root.display());
        Ui::meta("output", destination.display());
        Ui::meta("entries", entries.len());

        if entries.is_empty() {
            Ui::warn("No C++ source files found.");
        } else {
            Ui::ok(format!("Generated {} compile command(s)", entries.len()));
        }

        Ok(())
    }

    /// Splits `compiler_cmd` into non-empty argument tokens, failing if none are present.
    fn compiler_tokens(compiler_cmd: &str) -> Result<Vec<String>> {
        let tokens: Vec<String> = compiler_cmd
            .split_whitespace()
            .map(str::to_string)
            .collect();
        if tokens.is_empty() {
            anyhow::bail!("Compiler command cannot be empty");
        }
        Ok(tokens)
    }

    /// Recursively appends all `.cpp` files under `dir` into `out`, skipping ignored directories.
    fn collect_cpp_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
        let entries = fs::read_dir(dir)
            .with_context(|| format!("Failed to read directory {}", dir.display()))?;

        for entry in entries {
            let entry = entry?;
            let file_type = entry.file_type()?;
            let path = entry.path();

            if file_type.is_dir() {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if SKIPPED_DIRS.contains(&name_str.as_ref()) {
                    continue;
                }
                Self::collect_cpp_files(&path, out)?;
                continue;
            }

            if file_type.is_file() && Self::is_cpp_source(&path) {
                out.push(path);
            }
        }

        Ok(())
    }

    /// Returns `true` when `path` has a case-insensitive `.cpp` extension.
    fn is_cpp_source(path: &Path) -> bool {
        path.extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cpp"))
    }

    /// Constructs a [`CompileCommandEntry`] for `file` using `config` and resolved include directories.
    fn build_entry(
        directory: &str,
        file: &Path,
        compiler_tokens: &[String],
        config: &Configuration,
    ) -> CompileCommandEntry {
        let canonical_file = file.canonicalize().unwrap_or_else(|_| file.to_path_buf());
        let file_str = canonical_file.to_string_lossy().into_owned();

        let mut arguments = Vec::with_capacity(compiler_tokens.len() + 16);
        arguments.extend(compiler_tokens.iter().cloned());
        arguments.push(format!("-std=c++{}", config.build.std));
        for flag in Compiler::WARNING_FLAGS {
            arguments.push(flag.to_string());
        }
        arguments.push("-O2".to_string());

        for include_dir in PathUtilities::get_include_dirs(&[], config, &canonical_file) {
            arguments.push("-I".to_string());
            arguments.push(include_dir.to_string_lossy().into_owned());
        }

        arguments.push("-c".to_string());
        arguments.push(file_str.clone());

        CompileCommandEntry {
            directory: directory.to_string(),
            file: file_str,
            arguments,
        }
    }

    /// Resolves the output file path from `out_path` or `<root>/compile_commands.json`.
    fn resolve_output_path(root: &Path, out_path: Option<&Path>) -> PathBuf {
        match out_path {
            Some(path) => path.to_path_buf(),
            None => root.join("compile_commands.json"),
        }
    }

    /// Serializes `entries` as pretty-printed JSON and writes them to `destination`.
    fn write_database(destination: &Path, entries: &[CompileCommandEntry]) -> Result<()> {
        match destination.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => {
                fs::create_dir_all(parent).with_context(|| {
                    format!(
                        "Failed to create compilation database directory {}",
                        parent.display()
                    )
                })?;
            }
            _ => {}
        }

        let json = serde_json::to_string_pretty(entries)
            .context("Failed to serialize compile_commands.json")?;
        fs::write(destination, json).with_context(|| {
            format!(
                "Failed to write compilation database to {}",
                destination.display()
            )
        })?;

        Ok(())
    }
}
