// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-20
//! argument types for bundling, formatting, profiling, diagnostics, and compilation databases.
use crate::bundler::{BundleOptions, BundleStrategyKind, Bundler, MinifyLevel};
use crate::config::settings::Configuration;
use crate::core::compdb::CompDb;
use crate::core::doctor::Doctor;
use crate::core::formatter::Formatter;
use crate::core::profiler::{ProfileOptions, Profiler};
use anyhow::Result;
use clap::{Args, ValueHint};
use std::path::PathBuf;

/// arguments for the `argo bundle` subcommand.
#[derive(Args)]
pub struct BundleArgs {
    /// entry source file for the bundle.
    #[arg(value_hint = ValueHint::FilePath, help = "Entry point C++ source file containing `main()`")]
    pub file: PathBuf,

    /// destination path for the generated bundle.
    #[arg(
        short,
        long,
        help = "Destination path for the bundled output (default: `<stem>_bundled.cpp`)"
    )]
    pub out: Option<PathBuf>,

    /// additional directories searched for included headers.
    #[arg(
        short = 'I',
        long = "include",
        help = "Directory paths to search when resolving custom `#include` headers"
    )]
    pub include_dirs: Vec<String>,

    /// removes unused declarations from the generated bundle.
    #[arg(
        short = 'M',
        long,
        help = "Aggressively compress and minify identifiers using preprocessor macros"
    )]
    pub minify: bool,

    /// header resolution strategy used during bundling.
    #[arg(
        long,
        value_enum,
        help = "Header bundling strategy (`tree-sitter`, `clang`, `topological`, or `auto`)"
    )]
    pub strategy: Option<BundleStrategyKind>,

    /// checks the generated bundle for validity.
    #[arg(
        long,
        help = "Verify bundled C++ syntax with `-fsyntax-only` before writing the output"
    )]
    pub verify: bool,

    /// removes local-only conditional sections.
    #[arg(
        long,
        help = "Strip `#ifdef LOCAL` / `#ifndef LOCAL` debug blocks from the bundled output"
    )]
    pub strip_local: bool,

    /// copies the generated bundle to the clipboard.
    #[arg(
        long,
        help = "Copy the final bundled source code to the system clipboard"
    )]
    pub copy: bool,

    /// keeps all entry-file declarations without shaking.
    #[arg(
        long,
        help = "Keep all entry-file top-level declarations without shaking"
    )]
    pub keep_entry: bool,

    /// keeps all methods inside retained structs and classes.
    #[arg(long, help = "Keep all methods inside retained structs and classes")]
    pub keep_methods: bool,

    /// retains standard C++ headers even when `<bits/stdc++.h>` is present.
    #[arg(
        long,
        help = "Keep standard C++ headers even when `<bits/stdc++.h>` is present"
    )]
    pub no_dedup_includes: bool,

    /// minification profile applied when minifying.
    #[arg(
        long,
        value_enum,
        help = "Minification profile (`standard` or `aggressive`)"
    )]
    pub minify_level: Option<MinifyLevel>,

    /// enables aggressive minification and implies `--minify`.
    #[arg(long, help = "Enable aggressive minification (implies `--minify`)")]
    pub aggressive_minify: bool,

    /// allows fallback to `tree-sitter` if `clang++` is unavailable.
    #[arg(long, help = "Fall back to `tree-sitter` if `clang++` is unavailable")]
    pub fallback: bool,
}

impl BundleArgs {
    /// resolves CLI flags and workspace defaults into concrete `BundleOptions`.
    pub fn resolve_options(&self, config: &Configuration) -> BundleOptions {
        let strategy = self.strategy.unwrap_or(config.bundle.strategy);
        let strip_local = self.strip_local || config.bundle.strip_local;
        let minify = self.minify || self.aggressive_minify || self.minify_level.is_some();
        let minify_level = if self.aggressive_minify {
            Some(MinifyLevel::Aggressive)
        } else {
            self.minify_level.or(Some(config.bundle.minify_level))
        };

        BundleOptions {
            out: self.out.clone(),
            include_dirs: self.include_dirs.clone(),
            minify,
            strategy,
            verify: self.verify,
            strip_local,
            copy: self.copy,
            keep_entry: self.keep_entry,
            keep_methods: self.keep_methods,
            no_dedup_includes: self.no_dedup_includes,
            minify_level,
            fallback: self.fallback,
        }
    }

    /// executes the `bundle` subcommand using the resolved configuration.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        let options = self.resolve_options(config);
        Bundler::execute_bundle(&self.file, options, config)
    }
}

/// arguments for the `argo format` subcommand.
#[derive(Args)]
pub struct FormatArgs {
    /// source file formatted as C++ code.
    #[arg(value_hint = ValueHint::FilePath, help = "C++ file to format")]
    pub file: PathBuf,
}

impl FormatArgs {
    /// executes the `format` subcommand.
    pub fn execute(self) -> Result<()> {
        Formatter::execute_format(&self.file)
    }
}

/// arguments for the `argo profile` subcommand.
#[derive(Args)]
pub struct ProfileArgs {
    /// binary or problem selected for profiling.
    #[arg(value_hint = ValueHint::FilePath, help = "Binary or problem name to profile (defaults to the newest compiled binary)")]
    pub target: Option<String>,

    /// input data supplied to the profiled program.
    #[arg(
        short,
        long,
        help = "Path to an input file or directory of test cases to benchmark against"
    )]
    pub input: Option<String>,

    /// name used to save profiling results.
    #[arg(
        long,
        value_name = "NAME",
        help = "Save collected profile metrics as a named snapshot under `.argo/profiles/<target>/`"
    )]
    pub save: Option<String>,

    /// saved baseline used for comparison.
    #[arg(
        long,
        value_name = "NAME",
        help = "Compare collected profile metrics against a previously saved snapshot"
    )]
    pub diff: Option<String>,
}

impl ProfileArgs {
    /// executes the `profile` subcommand using the resolved configuration.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        let options = ProfileOptions {
            target: self.target.as_deref(),
            input: self.input.as_deref(),
            save: self.save.as_deref(),
            diff: self.diff.as_deref(),
        };
        Profiler::profile_with(options, config)
    }
}

/// arguments for the `argo doctor` subcommand.
#[derive(Args)]
pub struct DoctorArgs;

impl DoctorArgs {
    /// executes the `doctor` subcommand.
    pub fn execute(self) -> Result<()> {
        Doctor::execute_doctor()
    }
}

/// arguments for the `argo compdb` subcommand.
#[derive(Args)]
pub struct CompdbArgs {
    /// workspace directory scanned for source files.
    #[arg(long, value_hint = ValueHint::DirPath, help = "Root workspace directory to scan recursively for `.cpp` files (defaults to `.`)")]
    pub dir: Option<PathBuf>,

    /// destination path for the compilation database.
    #[arg(short = 'o', long = "out", value_hint = ValueHint::FilePath, help = "Destination path for `compile_commands.json` (defaults to `<dir>/compile_commands.json`)")]
    pub out: Option<PathBuf>,
}

impl CompdbArgs {
    /// executes the `compdb` subcommand using the resolved configuration.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        CompDb::execute_compdb(self.dir.as_deref(), self.out.as_deref(), config)
    }
}

#[cfg(test)]
/// unit tests for CLI bundle option resolution.
mod tests {
    use super::BundleArgs;
    use crate::bundler::MinifyLevel;
    use crate::config::settings::Configuration;
    use clap::Parser;

    /// wrapper parser for testing `BundleArgs` flag parsing.
    #[derive(Parser)]
    struct TestCli {
        /// parsed bundle subcommand arguments.
        #[command(flatten)]
        args: BundleArgs,
    }

    /// verifies `--minify-level aggressive` and `--minify-level standard` imply `--minify`.
    #[test]
    fn minify_implied() {
        let config = Configuration::default();

        let agg_cli = TestCli::parse_from(["bundle", "--minify-level", "aggressive", "main.cpp"]);
        let agg_opts = agg_cli.args.resolve_options(&config);
        assert!(agg_opts.minify);
        assert_eq!(agg_opts.minify_level, Some(MinifyLevel::Aggressive));

        let std_cli = TestCli::parse_from(["bundle", "--minify-level", "standard", "main.cpp"]);
        let std_opts = std_cli.args.resolve_options(&config);
        assert!(std_opts.minify);
        assert_eq!(std_opts.minify_level, Some(MinifyLevel::Standard));

        let default_cli = TestCli::parse_from(["bundle", "main.cpp"]);
        let default_opts = default_cli.args.resolve_options(&config);
        assert!(!default_opts.minify);
    }
}
