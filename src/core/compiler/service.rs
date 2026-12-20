// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19

//! compiler build orchestration and output-path management.

use super::BuildArguments;
use crate::config::settings::Configuration;
use crate::core::pch::PchManager;
use crate::utils::paths::{PathUtilities, ProjectLayout};
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// coordinates c++ and assembly compilation, diagnostics, sanitizer probing, and target resolution.
pub struct Compiler;

impl Compiler {
    /// compiles `file` in release mode using `config` and optional CLI overrides.
    pub fn execute_build(
        file: &Path,
        cli_includes: &[String],
        std_override: Option<u32>,
        mode_override: Option<&str>,
        config: &Configuration,
    ) -> Result<()> {
        Self::build_with(
            file,
            cli_includes,
            std_override,
            mode_override,
            None,
            config,
        )
    }

    /// compiles `file` in release mode using `config` and optional CLI overrides including pch.
    pub fn build_with(
        file: &Path,
        cli_includes: &[String],
        std_override: Option<u32>,
        mode_override: Option<&str>,
        pch_override: Option<bool>,
        config: &Configuration,
    ) -> Result<()> {
        let std_ver = std_override.unwrap_or(config.build.std);
        let dirs = PathUtilities::include_dirs(cli_includes, config, file);
        let use_pch = pch_override.unwrap_or(config.build.pch);

        Self::print_meta("Release Build", file, &config.build.compiler, std_ver);

        let mode = mode_override.unwrap_or_default().to_lowercase();
        let args = BuildArguments::new()
            .file(file)
            .debug(false)
            .includes(&dirs)
            .cmd(config.build.compiler.clone())
            .std(std_ver)
            .log(config.build.log_file)
            .mode(mode)
            .pch(use_pch);

        Self::build(args).map(|_| ())
    }

    /// compiles `file` in debug mode with sanitizers when supported.
    pub fn execute_debug(
        file: &Path,
        cli_includes: &[String],
        std_override: Option<u32>,
        config: &Configuration,
    ) -> Result<()> {
        Self::debug_with(file, cli_includes, std_override, None, config)
    }

    /// compiles `file` in debug mode with sanitizers and optional pch override.
    pub fn debug_with(
        file: &Path,
        cli_includes: &[String],
        std_override: Option<u32>,
        pch_override: Option<bool>,
        config: &Configuration,
    ) -> Result<()> {
        let std_ver = std_override.unwrap_or(config.build.std);
        let dirs = PathUtilities::include_dirs(cli_includes, config, file);
        let use_pch = pch_override.unwrap_or(config.build.pch);

        Self::print_meta("Debug Build", file, &config.build.compiler, std_ver);

        let args = BuildArguments::new()
            .file(file)
            .debug(true)
            .includes(&dirs)
            .cmd(config.build.compiler.clone())
            .std(std_ver)
            .log(config.build.log_file)
            .mode("")
            .pch(use_pch);

        Self::build(args).map(|_| ())
    }

    /// compiles `args.file` into `.argo/<stem>.out` and records `.argo/<stem>.meta.json`.
    pub fn build(args: BuildArguments) -> Result<PathBuf> {
        Self::validate_file(&args.file)?;
        let _cache_dir = Self::setup_cache(&args.file)?;
        let out_binary = Self::binary_path(&args.file);

        let mut command = Self::create_base(&args, !args.log_file)?;

        println!();
        command.arg(&args.file).arg("-o").arg(&out_binary);

        Self::run_build(&mut command, &args)?;

        let sanitizers = args.debug
            && !Self::is_assembly(&args.file)
            && Self::has_sanitizers(&args.compiler_cmd);
        Self::write_meta(&args, sanitizers)?;

        Ok(out_binary)
    }

    /// returns `true` when `file` has a `.s` or `.asm` extension.
    pub fn is_assembly(file: &Path) -> bool {
        file.extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.to_lowercase())
            .is_some_and(|ext| ext == "s" || ext == "asm")
    }

    /// returns `true` when `file` has a `.cpp`, `.s`, or `.asm` extension.
    pub fn is_compilable(file: &Path) -> bool {
        let is_cpp = file
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cpp"));
        is_cpp || Self::is_assembly(file)
    }

    /// compiles `.cpp`, `.s`, or `.asm` source files via [`Self::build`] or verifies an existing binary.
    pub(crate) fn prepare_exec(path: &Path, config: &Configuration) -> Result<PathBuf> {
        if Self::is_compilable(path) {
            let dirs = PathUtilities::include_dirs(&[], config, path);
            let args = BuildArguments::new()
                .file(path)
                .includes(&dirs)
                .cmd(&config.build.compiler)
                .std(config.build.std)
                .log(config.build.log_file)
                .pch(config.build.pch);
            return Self::build(args);
        }

        if !path.is_file() {
            anyhow::bail!(
                "Executable does not exist or is not a file: {}",
                path.display()
            );
        }
        Ok(path.to_path_buf())
    }

    /// returns the expected `.argo/<stem>.out` binary path for `file`.
    pub fn binary_path(file: &Path) -> PathBuf {
        let layout = ProjectLayout::from_source(file);
        let stem = file.file_stem().unwrap_or_default().to_string_lossy();
        layout.binary(&stem)
    }

    /// parses `cmd_text` into a `Command` pre-populated with any trailing base flags.
    pub(crate) fn compiler_cmd(cmd_text: &str) -> Result<Command> {
        let binary = Self::compiler_bin(cmd_text)?;
        let mut command = Command::new(binary);
        let extra_args = cmd_text.split_whitespace().skip(1);
        command.args(extra_args);
        Ok(command)
    }

    /// prints build section header and source/compiler metadata to the terminal ui.
    fn print_meta(section: &str, file: &Path, compiler: &str, std_ver: u32) {
        Ui::section(section);
        Ui::meta("source", file.display());
        Ui::meta("compiler", compiler);

        if Self::is_assembly(file) {
            let arch = Self::target_arch(compiler)
                .map(|raw_arch| Self::format_arch(&raw_arch))
                .unwrap_or_else(|_| "Unknown".to_string());
            Ui::meta("type", format!("{} ASM", arch));
        } else {
            Ui::meta("std", format!("C++{}", std_ver));
        }
    }

    /// ensures the `.argo` cache directory exists beside `file` and returns its path.
    pub(super) fn setup_cache(file: &Path) -> Result<PathBuf> {
        let layout = ProjectLayout::from_source(file);
        let dir = layout.cache_dir();
        if !dir.exists() {
            Self::create_cache(&dir)?;
        }
        Ok(dir)
    }

    /// creates the `.argo` cache directory and writes a catch-all `.gitignore`.
    fn create_cache(dir: &Path) -> Result<()> {
        let dir_err = "Failed to create .argo cache directory";
        fs::create_dir_all(dir).context(dir_err)?;

        let gitignore = dir.join(".gitignore");
        let ignore_err = "Failed to write .gitignore in cache.";
        fs::write(gitignore, "*\n").context(ignore_err)?;

        Ok(())
    }

    /// constructs the base compiler `Command` with standard, warning, pch, include, and mode flags.
    pub(super) fn create_base(args: &BuildArguments, color_diag: bool) -> Result<Command> {
        let mut command = Self::compiler_cmd(&args.compiler_cmd)?;
        let is_asm = Self::is_assembly(&args.file);

        Self::apply_flags(
            &mut command,
            args.std_version,
            &args.mode,
            args.debug,
            &args.compiler_cmd,
            color_diag,
            is_asm,
        );

        if args.pch && !is_asm && PchManager::uses_bits(&args.file) {
            let sanitizers = args.debug && Self::has_sanitizers(&args.compiler_cmd);
            if let Some(pch_flags) = PchManager::prepare(args, sanitizers, None) {
                command.args(pch_flags);
            }
        }

        Self::include_flags(&mut command, &args.include_dirs);
        Self::mode_meta(args.debug, &args.mode, &args.compiler_cmd, is_asm);

        Ok(command)
    }

    /// delegates compiler process execution and result reporting.
    pub(super) fn run_build(command: &mut Command, args: &BuildArguments) -> Result<()> {
        super::io::CompilerIo::run_build(command, args)
    }

    /// extracts the compiler executable token from a whitespace-separated command string.
    pub(super) fn compiler_bin(cmd_text: &str) -> Result<&str> {
        match cmd_text.split_whitespace().next() {
            Some(binary) => Ok(binary),
            None => anyhow::bail!("Compiler command cannot be empty"),
        }
    }

    /// verifies that `file` points to an existing regular file rather than a directory or missing path.
    pub(super) fn validate_file(file: &Path) -> Result<()> {
        if !file.is_file() {
            anyhow::bail!(
                "Invalid target: '{}' is a directory or does not exist",
                file.display()
            );
        }
        Ok(())
    }
}
