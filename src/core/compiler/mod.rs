mod fuzzy;
mod metadata;
mod peek;
mod toolchain;

pub use metadata::BuildMetadata;
pub use peek::PeekOptions;

use crate::config::settings::Configuration;
use crate::core::pch::PchManager;
use crate::utils::paths::{PathUtilities, ProjectLayout};
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use colored::Colorize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Coordinates C++ and assembly compilation, diagnostics, sanitizer probing, and target resolution.
pub struct Compiler;

/// Aggregated error and warning counts parsed from compiler stderr output.
struct CompilerDiag {
    /// Number of error or fatal error lines detected.
    errors: usize,
    /// Number of warning lines detected.
    warnings: usize,
    /// First trimmed error diagnostic line, if any.
    first: Option<String>,
}

/// Builder configuring compiler invocation flags, target paths, and logging behavior.
pub struct BuildArguments {
    /// Source file path to compile.
    pub file: PathBuf,
    /// Include search paths passed as `-I` flags.
    pub include_dirs: Vec<PathBuf>,
    /// Compiler executable and optional base flags.
    pub compiler_cmd: String,
    /// Optimization mode (`o3`, `ofast`, or default `-O2`).
    pub mode: String,
    /// Whether debug flags and sanitizers should be enabled.
    pub debug: bool,
    /// C++ standard version passed to `-std=c++<n>`.
    pub std_version: u32,
    /// Whether compiler diagnostics should be captured to `.argo/<stem>.errors`.
    pub log_file: bool,
    /// Whether `<bits/stdc++.h>` precompiled header caching is enabled.
    pub pch: bool,
}

impl Default for BuildArguments {
    /// Returns default `BuildArguments` using C++20 with logging and debug disabled.
    fn default() -> Self {
        Self::new()
    }
}

impl BuildArguments {
    /// Creates an empty `BuildArguments` builder defaulting to C++20.
    pub fn new() -> Self {
        Self {
            file: PathBuf::new(),
            include_dirs: Vec::new(),
            compiler_cmd: String::new(),
            mode: String::new(),
            debug: false,
            std_version: 20,
            log_file: false,
            pch: false,
        }
    }

    /// Sets the target source file path.
    pub fn file(mut self, path: &Path) -> Self {
        self.file = path.to_path_buf();
        self
    }

    /// Enables or disables debug mode compilation.
    pub fn debug(mut self, debug: bool) -> Self {
        self.debug = debug;
        self
    }

    /// Sets the include search directories passed to the compiler.
    pub fn includes(mut self, paths: &[PathBuf]) -> Self {
        self.include_dirs = paths.to_vec();
        self
    }

    /// Sets the compiler command string.
    pub fn cmd(mut self, cmd: impl Into<String>) -> Self {
        self.compiler_cmd = cmd.into();
        self
    }

    /// Sets the C++ standard version.
    pub fn std(mut self, version: u32) -> Self {
        self.std_version = version;
        self
    }

    /// Enables or disables writing compiler diagnostics to an error log file.
    pub fn log(mut self, value: bool) -> Self {
        self.log_file = value;
        self
    }

    /// Sets the release optimization mode string.
    pub fn mode(mut self, mode: impl Into<String>) -> Self {
        self.mode = mode.into();
        self
    }

    /// Enables or disables `<bits/stdc++.h>` precompiled header caching.
    pub fn pch(mut self, enabled: bool) -> Self {
        self.pch = enabled;
        self
    }
}

impl Compiler {
    /// Default warning and local macro flags applied to C++ builds.
    pub(crate) const WARNING_FLAGS: [&str; 4] = ["-Wall", "-Wextra", "-Wshadow", "-DLOCAL"];
    /// Sanitizer flags enabled for debug C++ builds when supported.
    const SANITIZER_FLAGS: [&str; 2] = ["-fsanitize=address,undefined", "-fno-omit-frame-pointer"];
    /// Optimization and debug-info flags for debug builds.
    const DEBUG_FLAGS: [&str; 2] = ["-g", "-O1"];
    /// Default release optimization flag.
    const OPTIMISED_DEFAULT: &str = "-O2";
    /// Aggressive release optimization flag for `o3` mode.
    const OPTIMISED_MAXIMUM: &str = "-O3";
    /// Fast-math release optimization flags for `ofast` mode.
    const OPTIMISED_BREAKING: [&str; 2] = ["-O3", "-ffast-math"];

    /// Compiles `file` in release mode using `config` and optional CLI overrides.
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

    /// Compiles `file` in release mode using `config` and optional CLI overrides including PCH.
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

    /// Compiles `file` in debug mode with sanitizers when supported.
    pub fn execute_debug(
        file: &Path,
        cli_includes: &[String],
        std_override: Option<u32>,
        config: &Configuration,
    ) -> Result<()> {
        Self::debug_with(file, cli_includes, std_override, None, config)
    }

    /// Compiles `file` in debug mode with sanitizers and optional PCH override.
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

    /// Compiles `args.file` into `.argo/<stem>.out` and records `.argo/<stem>.meta.json`.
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

    /// Returns `true` when `file` has a `.s` or `.asm` extension.
    pub fn is_assembly(file: &Path) -> bool {
        file.extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.to_lowercase())
            .is_some_and(|ext| ext == "s" || ext == "asm")
    }

    /// Returns `true` when `file` has a `.cpp`, `.s`, or `.asm` extension.
    pub fn is_compilable(file: &Path) -> bool {
        let is_cpp = file
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cpp"));
        is_cpp || Self::is_assembly(file)
    }

    /// Compiles `.cpp`, `.s`, or `.asm` source files via [`Self::build`] or verifies an existing binary.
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

    /// Returns the expected `.argo/<stem>.out` binary path for `file`.
    pub fn binary_path(file: &Path) -> PathBuf {
        let layout = ProjectLayout::from_source(file);
        let stem = file.file_stem().unwrap_or_default().to_string_lossy();
        layout.binary(&stem)
    }

    /// Applies language standard, warning, diagnostic color, and optimization/sanitizer flags to `command`.
    pub(crate) fn apply_flags(
        command: &mut Command,
        std_ver: u32,
        mode: &str,
        debug: bool,
        compiler_cmd: &str,
        color_diag: bool,
        is_asm: bool,
    ) {
        Self::common_flags(command, std_ver, color_diag, is_asm);

        if debug {
            Self::debug_flags(command, compiler_cmd, is_asm);
        } else {
            Self::release_flags(command, mode);
        }
    }

    /// Parses `cmd_text` into a `Command` pre-populated with any trailing base flags.
    pub(crate) fn compiler_cmd(cmd_text: &str) -> Result<Command> {
        let binary = Self::compiler_bin(cmd_text)?;
        let mut command = Command::new(binary);
        let extra_args = cmd_text.split_whitespace().skip(1);
        command.args(extra_args);
        Ok(command)
    }

    /// Prints build section header and source/compiler metadata to the terminal UI.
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

    /// Ensures the `.argo` cache directory exists beside `file` and returns its path.
    pub(super) fn setup_cache(file: &Path) -> Result<PathBuf> {
        let layout = ProjectLayout::from_source(file);
        let dir = layout.cache_dir();
        if !dir.exists() {
            Self::create_cache(&dir)?;
        }
        Ok(dir)
    }

    /// Creates the `.argo` cache directory and writes a catch-all `.gitignore`.
    fn create_cache(dir: &Path) -> Result<()> {
        let dir_err = "Failed to create .argo cache directory";
        fs::create_dir_all(dir).context(dir_err)?;

        let gitignore = dir.join(".gitignore");
        let ignore_err = "Failed to write .gitignore in cache.";
        fs::write(gitignore, "*\n").context(ignore_err)?;

        Ok(())
    }

    /// Constructs the base compiler `Command` with standard, warning, PCH, include, and mode flags.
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

        if args.pch && !is_asm && PchManager::uses_bits_stdc(&args.file) {
            let sanitizers = args.debug && Self::has_sanitizers(&args.compiler_cmd);
            if let Some(pch_flags) = PchManager::prepare(args, sanitizers, None) {
                command.args(pch_flags);
            }
        }

        Self::include_flags(&mut command, &args.include_dirs);
        Self::mode_meta(args.debug, &args.mode, &args.compiler_cmd, is_asm);

        Ok(command)
    }

    /// Executes `command` either with diagnostic file logging or direct terminal output.
    pub(super) fn run_build(command: &mut Command, args: &BuildArguments) -> Result<()> {
        if args.log_file {
            let layout = ProjectLayout::from_source(&args.file);
            let target = args.file.file_stem().unwrap_or_default().to_string_lossy();
            let error_file = layout.error_log(&target);
            Self::logged_exec(command, &args.compiler_cmd, &error_file)
        } else {
            Self::standard_exec(command, &args.compiler_cmd)
        }
    }

    /// Appends language standard, warning, and diagnostic color flags to `command`.
    fn common_flags(command: &mut Command, std_ver: u32, color_diag: bool, is_asm: bool) {
        if !is_asm {
            command.arg(format!("-std=c++{}", std_ver));
            command.args(Self::WARNING_FLAGS);
        }

        if color_diag {
            command.arg("-fdiagnostics-color=always");
        }
    }

    /// Appends `-I <dir>` flags for every include directory in `include_dirs`.
    fn include_flags(command: &mut Command, include_dirs: &[PathBuf]) {
        for dir in include_dirs {
            command.arg("-I").arg(dir);
        }
    }

    /// Applies debug optimization flags and enables sanitizers for C++ targets when supported.
    fn debug_flags(command: &mut Command, compiler_cmd: &str, is_asm: bool) {
        command.args(Self::DEBUG_FLAGS);

        if !is_asm && Self::has_sanitizers(compiler_cmd) {
            command.args(Self::SANITIZER_FLAGS);
        }
    }

    /// Applies release optimization flags according to `mode` (`ofast`, `o3`, or default `-O2`).
    fn release_flags(command: &mut Command, mode: &str) {
        match mode {
            "ofast" => {
                command.args(Self::OPTIMISED_BREAKING);
            }
            "o3" => {
                command.arg(Self::OPTIMISED_MAXIMUM);
            }
            _ => {
                command.arg(Self::OPTIMISED_DEFAULT);
            }
        }
    }

    /// Prints build mode or sanitizer status metadata to the terminal UI.
    fn mode_meta(debug: bool, mode: &str, compiler_cmd: &str, is_asm: bool) {
        if debug {
            if is_asm {
                Ui::meta("sanitizers", "disabled (assembly)");
            } else if Self::has_sanitizers(compiler_cmd) {
                Ui::meta("sanitizers", "address, undefined");
            } else {
                Ui::meta("sanitizers", "unavailable");
            }
            return;
        }

        match mode {
            "ofast" => Ui::meta("mode", Self::OPTIMISED_BREAKING.join(" ")),
            "o3" => Ui::meta("mode", Self::OPTIMISED_MAXIMUM),
            _ => Ui::meta("mode", Self::OPTIMISED_DEFAULT),
        }
    }

    /// Extracts the compiler executable token from a whitespace-separated command string.
    fn compiler_bin(cmd_text: &str) -> Result<&str> {
        match cmd_text.split_whitespace().next() {
            Some(binary) => Ok(binary),
            None => anyhow::bail!("Compiler command cannot be empty"),
        }
    }

    /// Runs `command`, writes combined stdout/stderr to `error_file`, and summarizes diagnostics.
    fn logged_exec(command: &mut Command, compiler_cmd: &str, error_file: &Path) -> Result<()> {
        let output = match command.output() {
            Ok(output) => output,
            Err(_) => {
                let binary = Self::compiler_bin(compiler_cmd)?;
                anyhow::bail!("Failed to invoke '{binary}'. Is it installed?");
            }
        };

        let mut combined = Vec::new();
        combined.extend_from_slice(&output.stdout);
        combined.extend_from_slice(&output.stderr);
        fs::write(error_file, combined).context("Failed to write error log file")?;

        let stderr_text = String::from_utf8_lossy(&output.stderr);
        let diag = Self::parse_diag(&stderr_text);

        if !output.status.success() {
            let mut err_msg = format!(
                "compilation failed: {} errors, {} warnings",
                diag.errors, diag.warnings
            );

            if let Some(first_msg) = diag.first {
                let colored_msg = first_msg.trim().red();
                let dimmed_arrow = "↳".dimmed();
                err_msg.push_str(&format!("\n {} {}", dimmed_arrow, colored_msg));
            }

            let full_log = format!("full log saved to {}", error_file.display()).dimmed();
            err_msg.push_str(&format!("\n {} {}", "".cyan(), full_log));

            Err(anyhow::anyhow!(err_msg))
        } else if diag.warnings > 0 {
            Ui::warn(format!(
                "compiled successfully with {} warnings",
                diag.warnings
            ));
            Ui::info(format!("details saved to {}", error_file.display()));
            Ok(())
        } else {
            Ui::ok("compiled successfully");
            Ok(())
        }
    }

    /// Runs `command` with inherited stdio and prints a success message on zero exit status.
    fn standard_exec(command: &mut Command, compiler_cmd: &str) -> Result<()> {
        Self::exec_cmd(command, compiler_cmd)?;
        Ui::ok("compiled successfully");
        Ok(())
    }

    /// Counts errors and warnings and captures the first error line from `stderr`.
    fn parse_diag(stderr: &str) -> CompilerDiag {
        let mut errors: usize = 0;
        let mut warnings: usize = 0;
        let mut first = None;

        for line in stderr.lines() {
            let lowered = line.to_lowercase();
            if lowered.contains("error:") || lowered.contains("fatal error:") {
                errors += 1;
                if first.is_none() {
                    let trimmed = line.trim().to_string();
                    first = Some(trimmed);
                }
            } else if lowered.contains("warning:") {
                warnings += 1;
            }
        }

        CompilerDiag {
            errors,
            warnings,
            first,
        }
    }

    /// Verifies that `file` points to an existing regular file rather than a directory or missing path.
    pub(super) fn validate_file(file: &Path) -> Result<()> {
        if !file.is_file() {
            anyhow::bail!(
                "Invalid target: '{}' is a directory or does not exist",
                file.display()
            );
        }
        Ok(())
    }

    /// Executes `command` and maps spawn or non-zero exit failures into contextual errors.
    fn exec_cmd(command: &mut Command, compiler_cmd: &str) -> Result<()> {
        let status = command.status().map_err(|_| {
            let binary = Self::compiler_bin(compiler_cmd).unwrap_or_default();
            anyhow::anyhow!("Failed to invoke '{binary}'. Is it installed?")
        })?;

        if !status.success() {
            anyhow::bail!("compilation failed ({status})");
        }

        Ok(())
    }
}
