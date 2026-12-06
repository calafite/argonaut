/// Comment stripping utility for C and C++ source files.
pub mod comment;
/// Preprocessor `LOCAL` guard stripping utility for C and C++ source files.
pub mod local_strip;
/// C++ token-based minifier and macro compressor.
pub mod minify;
/// `#include` directive parser and search-path resolver.
pub mod resolver;
/// Bundling strategy implementations.
pub mod strategies;

use crate::config::settings::Configuration;
use crate::utils::clipboard::Clipboard;
use crate::utils::paths::PathUtilities;
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use local_strip::LocalStripper;
use resolver::Resolver;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use strategies::{BundleStrategy, topological::TopologicalInliner, tree_sitter::TreeSitterShaker};

/// Unix newline character.
pub const LINE_BREAK: char = '\n';
/// Carriage return character.
pub const CARRIAGE_RETURN: char = '\r';
/// Backslash escape character.
pub const BACKSLASH: char = '\\';
/// Underscore identifier character.
pub const UNDERSCORE: char = '_';
/// Reserved double-underscore prefix in C++ identifiers.
pub const DOUBLE_UNDERSCORE: &str = "__";
/// Forward slash character.
pub const SLASH: char = '/';
/// Asterisk character.
pub const STAR: char = '*';
/// Hash character starting preprocessor directives.
pub const HASH: char = '#';
/// Double-quote string delimiter character.
pub const QUOTE: char = '"';
/// Single-quote character literal and C++14 digit separator character.
pub const SINGLE_QUOTE: char = '\'';

/// Header bundling strategy selectable from the CLI or API.
#[derive(clap::ValueEnum, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BundleStrategyKind {
    /// Tree-sitter AST parsing with reachability-based dead-code elimination.
    #[default]
    TreeSitter,
    /// Depth-first topological header inlining without AST dead-code elimination.
    Topological,
}

/// RAII guard that deletes a temporary verification `.cpp` file on scope exit.
struct TempBundleFile {
    /// Filesystem path of the temporary verification file.
    path: PathBuf,
}

impl TempBundleFile {
    /// Creates a unique temporary `.cpp` file in `std::env::temp_dir()` containing `source`.
    fn create(source: &str) -> Result<Self> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let temp_dir = std::env::temp_dir();
        let pid = std::process::id();

        loop {
            let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = temp_dir.join(format!("argo_bundle_verify_{pid}_{seq}.cpp"));
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut file) => {
                    let guard = Self { path };
                    file.write_all(source.as_bytes())?;
                    file.flush()?;
                    return Ok(guard);
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err.into()),
            }
        }
    }
}

impl Drop for TempBundleFile {
    /// Removes the temporary file when the guard is dropped.
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Options customizing header bundling, local-guard stripping, minification, verification, and
/// clipboard copy.
#[derive(Debug, Clone, Default)]
pub struct BundleOptions {
    /// Optional custom destination path for the bundled output file.
    pub out: Option<PathBuf>,
    /// Additional include directories provided via CLI flags.
    pub include_dirs: Vec<String>,
    /// Whether to minify identifiers and macros after bundling.
    pub minify: bool,
    /// Header bundling strategy (`TreeSitter` or `Topological`).
    pub strategy: BundleStrategyKind,
    /// Whether to verify syntax with `-fsyntax-only` before writing the output file.
    pub verify: bool,
    /// Whether to strip `#ifdef LOCAL` / `#ifndef LOCAL` debug blocks from the bundled output.
    pub strip_local: bool,
    /// Whether to copy the final bundled source code to the system clipboard.
    pub copy: bool,
}

/// Orchestrates C++ header resolution, bundling, optional minification, and syntax verification.
pub struct Bundler {
    /// Include path resolver shared across bundling strategies.
    resolver: Resolver,
}

impl Bundler {
    /// Executes the `argo bundle` command with optional local-guard stripping, minification,
    /// syntax verification, and clipboard copy.
    pub fn execute_bundle(
        file: &Path,
        options: BundleOptions,
        config: &Configuration,
    ) -> Result<()> {
        let directories = PathUtilities::get_include_dirs(&options.include_dirs, config, file);

        Ui::section("Bundler");
        Ui::meta("source", file.display());

        let bundler = Self::new(directories);
        let mut bundled = bundler.bundle_with_strategy(file, options.strategy)?;

        if options.strip_local {
            Ui::meta("strip-local", "enabled");
            bundled = LocalStripper::strip_local(&bundled);
        }

        if options.minify {
            Ui::meta("minify", "enabled");
            let original_len = bundled.len();
            bundled = minify::Minifier::minify(&bundled);
            let new_len = bundled.len();
            let reduction = if original_len > 0 {
                100.0 - (new_len as f64 / original_len as f64) * 100.0
            } else {
                0.0
            };
            Ui::info(format!(
                "Compressed from {} bytes to {} bytes ({:.1}% reduction)",
                original_len, new_len, reduction
            ));
        }

        if options.verify {
            Self::verify_bundle(&bundled, config)?;
            Ui::ok("bundle syntax verified");
        }

        let out_path = match options.out {
            Some(path) => path,
            None => {
                let stem = file.file_stem().unwrap_or_default().to_string_lossy();
                file.with_file_name(format!("{}_bundled.cpp", stem))
            }
        };

        std::fs::write(&out_path, &bundled)?;
        Ui::ok(format!("bundled to {}", out_path.display()));

        if options.copy {
            let tool = Clipboard::copy_text(&bundled)?;
            Ui::ok(format!("copied bundle to clipboard via {}", tool));
        }
        Ok(())
    }

    /// Creates a new [`Bundler`] configured with the given include search directories.
    pub fn new(include_dirs: Vec<PathBuf>) -> Self {
        Self {
            resolver: Resolver::new(include_dirs),
        }
    }

    /// Bundles `entry_point` using the default [`BundleStrategyKind::TreeSitter`] strategy.
    pub fn bundle(&self, entry_point: &Path) -> Result<String> {
        self.bundle_with_strategy(entry_point, BundleStrategyKind::TreeSitter)
    }

    /// Bundles `entry_point` using the explicitly selected [`BundleStrategyKind`].
    pub fn bundle_with_strategy(
        &self,
        entry_point: &Path,
        strategy: BundleStrategyKind,
    ) -> Result<String> {
        if !entry_point.is_file() {
            anyhow::bail!(
                "Invalid target: '{}' is a directory or does not exist.",
                entry_point.display()
            );
        }

        match strategy {
            BundleStrategyKind::TreeSitter => {
                let mut shaker = TreeSitterShaker::new();
                shaker.bundle(entry_point, &self.resolver)
            }
            BundleStrategyKind::Topological => {
                let mut inliner = TopologicalInliner::new();
                inliner.bundle(entry_point, &self.resolver)
            }
        }
    }

    /// Checks that `source` parses and type-checks under the configured C++ compiler using
    /// `-fsyntax-only` on a temporary `.cpp` file.
    pub fn verify_bundle(source: &str, config: &Configuration) -> Result<()> {
        let temp = TempBundleFile::create(source)?;
        let std_flag = format!("-std=c++{}", config.build.std);
        let output = std::process::Command::new(&config.build.compiler)
            .arg(&std_flag)
            .arg("-fsyntax-only")
            .arg(&temp.path)
            .output()
            .with_context(|| {
                format!(
                    "Failed to execute compiler '{}' for bundle verification",
                    config.build.compiler
                )
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let first_error = stderr
                .lines()
                .map(str::trim)
                .find(|line| line.contains("error:"))
                .or_else(|| stderr.lines().map(str::trim).find(|line| !line.is_empty()))
                .unwrap_or("unknown compiler error");
            anyhow::bail!("Bundle syntax verification failed: {}", first_error);
        }

        Ok(())
    }
}

#[cfg(test)]
/// Unit tests for [`Bundler`].
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// Creates a unique temporary directory for bundler tests.
    fn temp_workspace(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("{prefix}_{}_{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Verifies strategy selection between `TreeSitter` and `Topological`.
    #[test]
    fn bundler_supports_tree_sitter_and_topological_strategies() {
        let dir = temp_workspace("argo_bundle_strat");
        let helper_h = dir.join("helper.hpp");
        let main_cpp = dir.join("main.cpp");

        std::fs::write(
            &helper_h,
            "int keep_me() { return 7; }\nint drop_me() { return 9; }\n",
        )
        .unwrap();
        std::fs::write(
            &main_cpp,
            "#include \"helper.hpp\"\nint main() { return keep_me(); }\n",
        )
        .unwrap();

        let bundler = Bundler::new(vec![dir.clone()]);
        let ts_out = bundler
            .bundle_with_strategy(&main_cpp, BundleStrategyKind::TreeSitter)
            .unwrap();
        let topo_out = bundler
            .bundle_with_strategy(&main_cpp, BundleStrategyKind::Topological)
            .unwrap();

        assert!(ts_out.contains("keep_me"));
        assert!(!ts_out.contains("drop_me"));
        assert!(topo_out.contains("keep_me"));
        assert!(topo_out.contains("drop_me"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Verifies `verify_bundle` succeeds on valid C++ and fails with diagnostics on invalid C++.
    #[test]
    fn verify_bundle_validates_syntax_and_reports_errors() {
        let config = Configuration::default();
        assert!(Bundler::verify_bundle("int main() { return 0; }\n", &config).is_ok());

        let err =
            Bundler::verify_bundle("int main() { return missing_symbol; }\n", &config).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("Bundle syntax verification failed:"));
    }
}
