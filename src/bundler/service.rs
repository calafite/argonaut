// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-20
//! executes bundling, optional transformations, and verification.

use super::minify;
use super::options::{BundleOptions, BundleStrategyKind, MinifyLevel, MinifyOptions};
use super::resolver::Resolver;
use super::strategies::{
    BundleStrategy,
    clang::{ClangConfig, ClangShaker},
    topological::TopologicalInliner,
    tree_sitter::TreeSitterShaker,
};
use crate::config::settings::Configuration;
use crate::utils::clipboard::Clipboard;
use crate::utils::paths::PathUtilities;
use crate::utils::temp::TempFile;
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// orchestrates C++ header resolution, bundling, optional minification, and syntax verification.
pub struct Bundler {
    /// include path resolver shared across bundling strategies.
    resolver: Resolver,
}

impl Bundler {
    /// runs the bundle workflow with optional local-guard stripping, minification,
    /// compiler verification, and clipboard copying.
    pub fn execute_bundle(
        file: &Path,
        options: BundleOptions,
        config: &Configuration,
    ) -> Result<()> {
        let directories = PathUtilities::include_dirs(&options.include_dirs, config, file);
        Ui::section("Bundler");
        Ui::meta("source", file.display());
        if options.strip_local {
            Ui::meta("strip-local", "enabled");
        }

        let bundler = Self::new(directories);
        let mut bundled = bundler.bundle_configured(file, &options, config)?;

        if options.minify {
            Ui::meta("minify", "enabled");

            let original_len = bundled.len();

            let minify_options = MinifyOptions {
                level: options.minify_level.unwrap_or(MinifyLevel::Standard),
                std_version: config.build.std,
            };
            bundled = minify::Minifier::minify_with(&bundled, &minify_options);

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

    /// creates a new bundler configured with the given include search directories.
    pub fn new(include_dirs: Vec<PathBuf>) -> Self {
        Self {
            resolver: Resolver::new(include_dirs),
        }
    }

    /// bundles an entry using the tree-based reachability strategy by default.
    pub fn bundle(&self, entry_point: &Path) -> Result<String> {
        self.bundle_with(entry_point, BundleStrategyKind::TreeSitter)
    }

    /// bundles an entry using the explicitly selected strategy.
    pub fn bundle_with(&self, entry_point: &Path, strategy: BundleStrategyKind) -> Result<String> {
        let options = BundleOptions {
            strategy,
            ..BundleOptions::default()
        };
        self.bundle_configured(entry_point, &options, &Configuration::default())
    }

    /// bundles an entry using full bundle options and user configuration.
    pub fn bundle_configured(
        &self,
        entry_point: &Path,
        options: &BundleOptions,
        config: &Configuration,
    ) -> Result<String> {
        if !entry_point.is_file() {
            anyhow::bail!(
                "Invalid target: '{}' is a directory or does not exist.",
                entry_point.display()
            );
        }

        let shake_opts = options.shake_options();
        match options.strategy {
            BundleStrategyKind::TreeSitter => {
                let mut shaker = TreeSitterShaker::with_options(shake_opts);
                shaker.bundle(entry_point, &self.resolver)
            }
            BundleStrategyKind::Topological => {
                let mut inliner = TopologicalInliner::with_strip(options.strip_local);
                inliner.bundle(entry_point, &self.resolver)
            }
            BundleStrategyKind::Clang => {
                let compiler = ClangShaker::resolve_compiler(config);
                if !ClangShaker::is_available(&compiler) {
                    if options.fallback {
                        Ui::warn(format!(
                            "Clang compiler '{}' not found; falling back to tree-sitter strategy",
                            compiler
                        ));
                        let mut shaker = TreeSitterShaker::with_options(shake_opts);
                        return shaker.bundle(entry_point, &self.resolver);
                    }
                    anyhow::bail!(
                        "Clang compiler '{}' was not found. Install clang++, pass --strategy tree-sitter or --fallback, or run `argo doctor`.",
                        compiler
                    );
                }
                let clang_cfg = ClangConfig {
                    compiler,
                    std_version: config.build.std,
                    cache_dir: None,
                };
                let mut shaker = ClangShaker::with_options(shake_opts, clang_cfg);
                shaker.bundle(entry_point, &self.resolver)
            }
            BundleStrategyKind::Auto => {
                let compiler = ClangShaker::resolve_compiler(config);
                if ClangShaker::is_available(&compiler) {
                    let clang_cfg = ClangConfig {
                        compiler,
                        std_version: config.build.std,
                        cache_dir: None,
                    };
                    let mut shaker = ClangShaker::with_options(shake_opts, clang_cfg);
                    shaker.bundle(entry_point, &self.resolver)
                } else {
                    Ui::info("clang++ not found; falling back to tree-sitter strategy");
                    let mut shaker = TreeSitterShaker::with_options(shake_opts);
                    shaker.bundle(entry_point, &self.resolver)
                }
            }
        }
    }

    /// checks source syntax with the configured compiler and reports its first diagnostic.
    pub fn verify_bundle(source: &str, config: &Configuration) -> Result<()> {
        let temp = TempFile::create("bundle-verify", "cpp", source.as_bytes())?;

        let std_flag = format!("-std=c++{}", config.build.std);

        let spawn_err = || {
            format!(
                "Failed to execute compiler '{}' for bundle verification",
                config.build.compiler
            )
        };

        let output = std::process::Command::new(&config.build.compiler)
            .arg(&std_flag)
            .arg("-fsyntax-only")
            .arg(temp.path())
            .output()
            .with_context(spawn_err)?;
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
