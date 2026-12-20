// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19
//! argument types for bundling, formatting, profiling, diagnostics, and compilation databases.
use crate::bundler::{BundleOptions, BundleStrategyKind, Bundler};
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
    #[arg(long, value_enum, default_value_t = BundleStrategyKind::TreeSitter, help = "Header bundling strategy to apply (`tree-sitter` or `topological`)")]
    pub strategy: BundleStrategyKind,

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
}

impl BundleArgs {
    /// executes the `bundle` subcommand using the resolved configuration.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        let options = BundleOptions {
            out: self.out,
            include_dirs: self.include_dirs,
            minify: self.minify,
            strategy: self.strategy,
            verify: self.verify,
            strip_local: self.strip_local,
            copy: self.copy,
        };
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
