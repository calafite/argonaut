// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19
//! argument types for compilation, debugging, and assembly inspection commands.
use crate::config::settings::Configuration;
use crate::core::compiler::{Compiler, PeekOptions};
use anyhow::Result;
use clap::{Args, ValueHint};
use std::path::PathBuf;

/// arguments for the `argo build` subcommand.
#[derive(Args)]
pub struct BuildArgs {
    /// source file passed to the compiler.
    #[arg(value_hint = ValueHint::FilePath, help = "Source file to compile (.cpp, .s, or .asm)")]
    pub file: PathBuf,

    /// additional directories searched for included headers.
    #[arg(
        short = 'I',
        long = "include",
        help = "Additional include directories passed via -I (repeatable)"
    )]
    pub include_dirs: Vec<String>,

    /// language standard used for C++ compilation.
    #[arg(
        short = 's',
        long = "std",
        help = "C++ Standard version [default: 20] (e.g. 17, 20, 23)"
    )]
    pub std: Option<u32>,

    /// optimization mode selected for the build.
    #[arg(
        short = 'm',
        long = "mode",
        help = "Optimization profile: 'default' (-O2), 'o3' (-O3), or 'ofast' (-O3 -ffast-math)"
    )]
    pub mode: Option<String>,

    /// requests precompiled headers for the build.
    #[arg(
        long,
        conflicts_with = "no_pch",
        help = "Enable `<bits/stdc++.h>` precompiled header caching for this build"
    )]
    pub pch: bool,

    /// disables precompiled headers for the build.
    #[arg(
        long,
        help = "Disable precompiled header caching even if enabled in configuration"
    )]
    pub no_pch: bool,
}

impl BuildArgs {
    /// executes the `build` subcommand using the resolved configuration.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        let pch_flag = pch_override(self.pch, self.no_pch);
        Compiler::build_with(
            &self.file,
            &self.include_dirs,
            self.std,
            self.mode.as_deref(),
            pch_flag,
            config,
        )
    }
}

/// arguments for the `argo debug` subcommand.
#[derive(Args)]
pub struct DebugArgs {
    /// source file compiled with debugging and runtime checks.
    #[arg(value_hint = ValueHint::FilePath, help = "Source file to compile with debug flags and runtime sanitizers")]
    pub file: PathBuf,

    /// additional directories searched for included headers.
    #[arg(
        short = 'I',
        long = "include",
        help = "Additional include directories passed via -I (repeatable)"
    )]
    pub include_dirs: Vec<String>,

    /// language standard used for C++ compilation.
    #[arg(
        short = 's',
        long = "std",
        help = "C++ Standard version [default: 20] (e.g. 17, 20, 23)"
    )]
    pub std: Option<u32>,

    /// requests precompiled headers for the build.
    #[arg(
        long,
        conflicts_with = "no_pch",
        help = "Enable `<bits/stdc++.h>` precompiled header caching for this build"
    )]
    pub pch: bool,

    /// disables precompiled headers for the build.
    #[arg(
        long,
        help = "Disable precompiled header caching even if enabled in configuration"
    )]
    pub no_pch: bool,
}

impl DebugArgs {
    /// executes the `debug` subcommand using the resolved configuration.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        let pch_flag = pch_override(self.pch, self.no_pch);
        Compiler::debug_with(&self.file, &self.include_dirs, self.std, pch_flag, config)
    }
}

/// arguments for the `argo peek` subcommand.
#[derive(Args)]
pub struct PeekArgs {
    /// source file compiled to assembly.
    #[arg(value_hint = ValueHint::FilePath, help = "C++ source file to compile to assembly")]
    pub file: PathBuf,

    /// destination path for generated assembly.
    #[arg(
        short,
        long,
        help = "Custom output destination path (default: `<stem>.s`)"
    )]
    pub out: Option<PathBuf>,

    /// includes debug information in generated assembly.
    #[arg(
        long,
        help = "Keep debug symbol directives and comments in the assembly output"
    )]
    pub debug: bool,

    /// uses reduced assembly output for inspection.
    #[arg(
        long,
        help = "Cross-compile to RISC-V 64 for minimal, human-readable assembly instructions"
    )]
    pub reduced: bool,

    /// additional directories searched for included headers.
    #[arg(
        short = 'I',
        long = "include",
        help = "Additional include directories passed via -I (repeatable)"
    )]
    pub include_dirs: Vec<String>,

    /// language standard used for C++ compilation.
    #[arg(
        short = 's',
        long = "std",
        help = "C++ Standard version [default: 20] (e.g. 17, 20, 23)"
    )]
    pub std: Option<u32>,

    /// optimization mode selected for compilation.
    #[arg(
        short = 'm',
        long = "mode",
        help = "Optimization profile: 'default' (-O2), 'o3' (-O3), or 'ofast' (-O3 -ffast-math)"
    )]
    pub mode: Option<String>,

    /// removes generated assembly files after inspection.
    #[arg(
        long,
        help = "Strip noisy assembler metadata directives and collapse blank lines"
    )]
    pub clean: bool,

    /// converts mangled C++ symbols to readable names.
    #[arg(long, help = "Demangle C++ symbols in emitted assembly via `c++filt`")]
    pub demangle: bool,

    /// compiled binary used for comparison.
    #[arg(
        long,
        value_name = "MODE",
        help = "Compare emitted assembly against another optimization mode (e.g. `o3`, `ofast`)"
    )]
    pub compare: Option<String>,
}

impl PeekArgs {
    /// executes the `peek` subcommand using the resolved configuration.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        let options = PeekOptions {
            out: self.out.as_deref(),
            debug: self.debug,
            reduced: self.reduced,
            clean: self.clean,
            demangle: self.demangle,
            compare: self.compare.as_deref(),
            include_dirs: &self.include_dirs,
            std: self.std,
            mode: self.mode.as_deref(),
        };
        Compiler::peek_with(&self.file, options, config)
    }
}

/// converts mutually exclusive precompiled header flags into an optional override.
fn pch_override(pch: bool, no_pch: bool) -> Option<bool> {
    if pch {
        Some(true)
    } else if no_pch {
        Some(false)
    } else {
        None
    }
}
