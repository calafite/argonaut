// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19

use crate::config::settings::Configuration;
use crate::core::compiler::Compiler;
use crate::utils::paths::PathUtilities;
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

/// directory names excluded while recursively scanning for C++ translation units.
const SKIPPED_DIRS: [&str; 3] = [".git", ".argo", "target"];

/// environment variables consulted for shared C++ include directories.
const INCLUDE_ENVS: [&str; 3] = ["CPATH", "CPLUS_INCLUDE_PATH", "INCLUDE"];

/// pre-expanded and canonicalized shared include paths reused across all entries.
struct BaseIncludes {
    /// include directories derived from configuration and compiler environment variables.
    global: Vec<PathBuf>,
    /// include directories derived from the current working directory.
    cwd: Vec<PathBuf>,
}

impl BaseIncludes {
    /// expands, canonicalizes, and deduplicates shared global and working include directories once.
    fn resolve(config: &Configuration) -> Self {
        let mut raw_global: Vec<PathBuf> = config
            .build
            .include_dirs
            .iter()
            .map(|dir| PathUtilities::expand_path(dir))
            .collect();

        for var in INCLUDE_ENVS {
            Self::push_env(&mut raw_global, var);
        }

        let mut raw_cwd = Vec::new();
        if let Ok(cwd) = std::env::current_dir() {
            let cwd_inc = cwd.join("include");
            if cwd_inc.exists() {
                raw_cwd.push(cwd_inc);
            }
            raw_cwd.push(cwd);
        }

        Self {
            global: Self::dedup_dirs(raw_global),
            cwd: Self::dedup_dirs(raw_cwd),
        }
    }

    /// appends expanded include paths from environment variable `var` into `dirs`.
    fn push_env(dirs: &mut Vec<PathBuf>, var: &str) {
        let value = match std::env::var(var) {
            Ok(value) => value,
            Err(_) => return,
        };
        for path in std::env::split_paths(&value) {
            dirs.push(PathUtilities::expand_path(&path.to_string_lossy()));
        }
    }

    /// canonicalizes and deduplicates `dirs` while preserving discovery order.
    fn dedup_dirs(dirs: Vec<PathBuf>) -> Vec<PathBuf> {
        let mut resolved = Vec::with_capacity(dirs.len());
        for dir in dirs {
            let canon = dir.canonicalize().unwrap_or(dir);
            if !resolved.contains(&canon) {
                resolved.push(canon);
            }
        }
        resolved
    }

    /// combines shared global includes, `file` parent includes, and working directory includes.
    fn for_file(&self, file: &Path) -> Vec<PathBuf> {
        let mut dirs = self.global.clone();

        if let Some(parent) = file.parent() {
            let parent_inc = parent.join("include");
            if parent_inc.exists() {
                let canon = parent_inc.canonicalize().unwrap_or(parent_inc);
                Self::push_unique(&mut dirs, canon);
            }
            Self::push_unique(&mut dirs, parent.to_path_buf());
        }

        for dir in &self.cwd {
            Self::push_unique(&mut dirs, dir.clone());
        }

        dirs
    }

    /// appends `dir` to `dirs` only when not already present.
    fn push_unique(dirs: &mut Vec<PathBuf>, dir: PathBuf) {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
}

/// single entry in a Clang JSON compilation database (`compile_commands.json`).
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct CompileCommandEntry {
    /// working directory from which the compiler invocation is issued.
    pub directory: String,
    /// path to the C++ source translation unit.
    pub file: String,
    /// full compiler argument list used to parse and analyze `file`.
    pub arguments: Vec<String>,
}

/// service for generating Clang `compile_commands.json` databases for argonaut workspaces.
pub struct CompDb;

impl CompDb {
    /// recursively discovers `.cpp` files under `root`, writes `compile_commands.json`, and returns all entries.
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

        let canon_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let directory = canon_root.to_string_lossy().into_owned();
        let tokens = Self::compiler_tokens(&config.build.compiler)?;
        let base_dirs = BaseIncludes::resolve(config);

        let mut sources = Vec::new();
        Self::collect_cpp(&canon_root, &mut sources)?;
        sources.sort();

        let entries: Vec<CompileCommandEntry> = sources
            .into_iter()
            .map(|file| Self::build_entry(&directory, &file, &tokens, &base_dirs, config))
            .collect();

        let destination = Self::output_path(root, out_path);
        Self::write_db(&destination, &entries)?;

        Ok(entries)
    }

    /// generates `compile_commands.json` for `dir` (defaulting to `.`) and prints a ui summary.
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

        let destination = Self::output_path(&root, out);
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

    /// splits `compiler_cmd` into non-empty argument tokens, failing if none are present.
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

    /// recursively appends all `.cpp` files under `dir` into `out`, skipping ignored directories.
    fn collect_cpp(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
        let read_err = || format!("Failed to read directory {}", dir.display());
        let entries = fs::read_dir(dir).with_context(read_err)?;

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
                Self::collect_cpp(&path, out)?;
                continue;
            }

            if file_type.is_file() && Self::is_cpp(&path) {
                out.push(path);
            }
        }

        Ok(())
    }

    /// returns `true` when `path` has a case-insensitive `.cpp` extension.
    fn is_cpp(path: &Path) -> bool {
        path.extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cpp"))
    }

    /// constructs a [`CompileCommandEntry`] for `file` using `config` and pre-resolved shared include directories.
    fn build_entry(
        directory: &str,
        file: &Path,
        tokens: &[String],
        base_dirs: &BaseIncludes,
        config: &Configuration,
    ) -> CompileCommandEntry {
        let canon_file = file.canonicalize().unwrap_or_else(|_| file.to_path_buf());
        let file_str = canon_file.to_string_lossy().into_owned();

        let mut arguments = Vec::with_capacity(tokens.len() + 16);
        arguments.extend(tokens.iter().cloned());
        arguments.push(format!("-std=c++{}", config.build.std));
        for flag in Compiler::WARNING_FLAGS {
            arguments.push(flag.to_string());
        }
        arguments.push("-O2".to_string());

        for include_dir in base_dirs.for_file(&canon_file) {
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

    /// resolves the output file path from `out_path` or `<root>/compile_commands.json`.
    fn output_path(root: &Path, out_path: Option<&Path>) -> PathBuf {
        match out_path {
            Some(path) => path.to_path_buf(),
            None => root.join("compile_commands.json"),
        }
    }

    /// serializes `entries` as pretty-printed JSON and writes them to `destination`.
    fn write_db(destination: &Path, entries: &[CompileCommandEntry]) -> Result<()> {
        match destination.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => {
                let dir_err = || {
                    format!(
                        "Failed to create compilation database directory {}",
                        parent.display()
                    )
                };
                fs::create_dir_all(parent).with_context(dir_err)?;
            }
            _ => {}
        }

        let json = serde_json::to_string_pretty(entries)
            .context("Failed to serialize compile_commands.json")?;
        let write_err = || {
            format!(
                "Failed to write compilation database to {}",
                destination.display()
            )
        };
        fs::write(destination, json).with_context(write_err)?;

        Ok(())
    }
}
