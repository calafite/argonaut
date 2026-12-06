use crate::core::pch::PchManager;
use crate::utils::paths::{PathUtilities, ProjectLayout};
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use colored::Colorize;
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// Monotonic counter used to construct collision-free temporary file paths.
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// Options controlling `argo peek` assembly generation, filtering, demangling, and mode comparison.
#[derive(Debug, Clone, Default)]
pub struct PeekOptions<'a> {
    /// Optional custom destination path for emitted assembly (defaults to `<stem>.s`).
    pub out: Option<&'a Path>,
    /// Keep debug flags and sanitizer instrumentation when compiling to assembly.
    pub debug: bool,
    /// Cross-compile to RISC-V 64 for compact, readable assembly output.
    pub reduced: bool,
    /// Strip assembler metadata directives and collapse excess blank lines.
    pub clean: bool,
    /// Demangle C++ symbol names using `c++filt`.
    pub demangle: bool,
    /// Optional secondary optimization mode to diff against the primary mode.
    pub compare: Option<&'a str>,
    /// Additional `-I` include directories supplied by the caller.
    pub include_dirs: &'a [String],
    /// Optional C++ standard version override (e.g., `17`, `20`, `23`).
    pub std: Option<u32>,
    /// Optional optimization profile override (`default`, `o3`, or `ofast`).
    pub mode: Option<&'a str>,
}

/// RAII guard that removes registered temporary files when dropped.
struct TempFileGuard {
    /// Filesystem paths scheduled for removal on drop.
    paths: Vec<PathBuf>,
}

impl TempFileGuard {
    /// Wraps `paths` so every file is removed when the guard leaves scope.
    fn new(paths: Vec<PathBuf>) -> Self {
        Self { paths }
    }
}

impl Drop for TempFileGuard {
    /// Removes all tracked temporary files, ignoring cleanup errors.
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = fs::remove_file(path);
        }
    }
}

/// Line-level edit operation produced by the pure-Rust LCS diff engine.
enum DiffOp<'a> {
    /// Line present identically in both inputs.
    Equal(&'a str),
    /// Line removed from the left input.
    Delete(&'a str),
    /// Line added in the right input.
    Insert(&'a str),
}

/// Coordinates C++ and assembly compilation, diagnostics, sanitizer probing, and binary target resolution.
pub struct Compiler;

/// Per-compiler cache storing whether `-fsanitize=address,undefined` is supported.
static HAS_SANITIZERS: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();

/// Aggregated error and warning counts parsed from compiler stderr output.
struct CompilerDiagnostics {
    /// Number of error or fatal error lines detected.
    errors: usize,
    /// Number of warning lines detected.
    warnings: usize,
    /// First trimmed error diagnostic line, if any.
    first: Option<String>,
}

/// Persisted metadata written alongside a compiled `.out` binary in `.argo/<stem>.meta.json`.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct BuildMetadata {
    /// Canonicalized (or fallback raw) path to the compiled source file.
    pub source_path: PathBuf,
    /// Source file modification timestamp in seconds since `UNIX_EPOCH`.
    pub source_mtime_secs: u64,
    /// Compiler command string used to produce the binary.
    pub compiler: String,
    /// C++ standard version (e.g., `20`).
    pub std_version: u32,
    /// Optimization mode identifier (empty for debug builds).
    pub mode: String,
    /// Whether the binary was built in debug mode.
    pub debug: bool,
    /// Whether sanitizers were enabled for the build.
    pub sanitizers: bool,
    /// Include directories passed via `-I` during compilation.
    pub include_dirs: Vec<PathBuf>,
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
            compiler_cmd: "".into(),
            mode: "".into(),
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
    /// Compiler arguments used to probe whether ASan/UBSan are supported.
    const SANITIZER_PROBE_FLAGS: [&str; 6] = [
        "-fsanitize=address,undefined",
        "-x",
        "c++",
        "-",
        "-o",
        "/dev/null",
    ];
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
        config: &crate::config::settings::Configuration,
    ) -> Result<()> {
        Self::execute_build_with_pch(
            file,
            cli_includes,
            std_override,
            mode_override,
            None,
            config,
        )
    }

    /// Compiles `file` in release mode using `config` and optional CLI overrides including PCH.
    pub fn execute_build_with_pch(
        file: &Path,
        cli_includes: &[String],
        std_override: Option<u32>,
        mode_override: Option<&str>,
        pch_override: Option<bool>,
        config: &crate::config::settings::Configuration,
    ) -> Result<()> {
        let std_version = std_override.unwrap_or(config.build.std);
        let directories = PathUtilities::get_include_dirs(cli_includes, config, file);
        let pch_enabled = pch_override.unwrap_or(config.build.pch);

        Self::print_metadata("Release Build", file, &config.build.compiler, std_version);

        let mode = mode_override.unwrap_or_default().to_lowercase();

        let args = BuildArguments::new()
            .file(file)
            .debug(false)
            .includes(&directories)
            .cmd(config.build.compiler.clone())
            .std(std_version)
            .log(config.build.log_file)
            .mode(mode)
            .pch(pch_enabled);

        Self::build(args).map(|_| ())
    }

    /// Compiles `file` in debug mode with sanitizers when supported.
    pub fn execute_debug(
        file: &Path,
        cli_includes: &[String],
        std_override: Option<u32>,
        config: &crate::config::settings::Configuration,
    ) -> Result<()> {
        Self::execute_debug_with_pch(file, cli_includes, std_override, None, config)
    }

    /// Compiles `file` in debug mode with sanitizers and optional PCH override.
    pub fn execute_debug_with_pch(
        file: &Path,
        cli_includes: &[String],
        std_override: Option<u32>,
        pch_override: Option<bool>,
        config: &crate::config::settings::Configuration,
    ) -> Result<()> {
        let std_version = std_override.unwrap_or(config.build.std);
        let directories = PathUtilities::get_include_dirs(cli_includes, config, file);
        let pch_enabled = pch_override.unwrap_or(config.build.pch);
        static EMPTY: &str = "";

        Self::print_metadata("Debug Build", file, &config.build.compiler, std_version);

        let args = BuildArguments::new()
            .file(file)
            .debug(true)
            .includes(&directories)
            .cmd(config.build.compiler.clone())
            .std(std_version)
            .log(config.build.log_file)
            .mode(EMPTY)
            .pch(pch_enabled);

        Self::build(args).map(|_| ())
    }

    /// Emits assembly for `file` using either the configured compiler or a RISC-V cross-compiler.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_peek(
        file: &Path,
        out: Option<&Path>,
        debug: bool,
        reduced: bool,
        cli_includes: &[String],
        std_override: Option<u32>,
        mode_override: Option<&str>,
        config: &crate::config::settings::Configuration,
    ) -> Result<()> {
        let options = PeekOptions {
            out,
            debug,
            reduced,
            clean: false,
            demangle: false,
            compare: None,
            include_dirs: cli_includes,
            std: std_override,
            mode: mode_override,
        };
        Self::execute_peek_with_options(file, options, config)
    }

    /// Emits assembly for `file` or diffs two optimization modes according to `options`.
    pub fn execute_peek_with_options(
        file: &Path,
        options: PeekOptions<'_>,
        config: &crate::config::settings::Configuration,
    ) -> Result<()> {
        if Self::is_assembly(file) {
            anyhow::bail!("Cannot peek assembly output of a pure assembly file.");
        }

        let std_version = options.std.unwrap_or(config.build.std);
        let directories = PathUtilities::get_include_dirs(options.include_dirs, config, file);

        Ui::section("Assembly Peek");
        Ui::meta("source", file.display());

        let compiler = if options.reduced {
            Self::cross_compiler(&config.build.compiler)
        } else {
            config.build.compiler.clone()
        };

        Ui::meta("compiler", &compiler);
        Ui::meta("std", format!("C++{}", std_version));

        if let Some(other_mode) = options.compare {
            return Self::compare_peek_modes(
                file,
                &compiler,
                std_version,
                &directories,
                &options,
                other_mode,
                config.build.log_file,
            );
        }

        let mode = options.mode.unwrap_or_default().to_lowercase();
        let args = Self::build_peek_arguments(
            file,
            options.debug,
            &directories,
            &compiler,
            std_version,
            config.build.log_file,
            &mode,
        );

        let output_path = Self::peek(args, options.out)?;
        if options.clean || options.demangle {
            let raw = fs::read_to_string(&output_path).with_context(|| {
                format!(
                    "Failed to read emitted assembly file {}",
                    output_path.display()
                )
            })?;
            let processed = Self::postprocess_assembly(&raw, options.clean, options.demangle);
            fs::write(&output_path, processed).with_context(|| {
                format!(
                    "Failed to write processed assembly file {}",
                    output_path.display()
                )
            })?;
        }

        Ok(())
    }

    /// Constructs `BuildArguments` configured for emitting assembly for a peek invocation.
    fn build_peek_arguments(
        file: &Path,
        debug: bool,
        directories: &[PathBuf],
        compiler: &str,
        std_version: u32,
        log_file: bool,
        mode: &str,
    ) -> BuildArguments {
        BuildArguments::new()
            .file(file)
            .debug(debug)
            .includes(directories)
            .cmd(compiler)
            .std(std_version)
            .log(log_file)
            .mode(mode)
    }

    /// Compiles both the primary mode and `other_mode` to temporary `.s` files, applies cleanup/demangling, and prints the unified diff.
    fn compare_peek_modes(
        file: &Path,
        compiler: &str,
        std_version: u32,
        directories: &[PathBuf],
        options: &PeekOptions<'_>,
        other_mode: &str,
        log_file: bool,
    ) -> Result<()> {
        let primary_label = match options.mode {
            Some(mode) if !mode.is_empty() => mode,
            _ => "default",
        };
        Ui::meta("compare", format!("{primary_label} vs {other_mode}"));

        let left_path = Self::unique_temp_path("peek_compare_left", "s");
        let right_path = Self::unique_temp_path("peek_compare_right", "s");
        let _guard = TempFileGuard::new(vec![left_path.clone(), right_path.clone()]);

        let left_args = Self::build_peek_arguments(
            file,
            options.debug,
            directories,
            compiler,
            std_version,
            log_file,
            &primary_label.to_lowercase(),
        );
        let right_args = Self::build_peek_arguments(
            file,
            options.debug,
            directories,
            compiler,
            std_version,
            log_file,
            &other_mode.to_lowercase(),
        );

        Self::peek(left_args, Some(&left_path))?;
        Self::peek(right_args, Some(&right_path))?;

        let left_raw = fs::read_to_string(&left_path).with_context(|| {
            format!(
                "Failed to read temporary assembly file {}",
                left_path.display()
            )
        })?;
        let right_raw = fs::read_to_string(&right_path).with_context(|| {
            format!(
                "Failed to read temporary assembly file {}",
                right_path.display()
            )
        })?;

        let left_asm = Self::postprocess_assembly(&left_raw, options.clean, options.demangle);
        let right_asm = Self::postprocess_assembly(&right_raw, options.clean, options.demangle);
        let diff = Self::diff_assembly(&left_asm, &right_asm, primary_label, other_mode);

        if diff.is_empty() {
            Ui::ok("assembly outputs are identical");
        } else {
            println!();
            Self::print_colored_diff(&diff);
        }

        Ok(())
    }

    /// Applies optional metadata cleaning and C++ symbol demangling to emitted assembly text.
    fn postprocess_assembly(asm: &str, clean: bool, demangle: bool) -> String {
        let cleaned = if clean {
            Self::clean_assembly(asm)
        } else {
            asm.to_string()
        };
        if demangle {
            Self::demangle_assembly(&cleaned)
        } else {
            cleaned
        }
    }

    /// Prints unified diff text with colorized `-`, `+`, `@@`, and header lines.
    fn print_colored_diff(diff: &str) {
        for line in diff.lines() {
            if line.starts_with("--- ") || line.starts_with("+++ ") {
                println!("{}", line.bold());
            } else if line.starts_with("@@") {
                println!("{}", line.cyan());
            } else if line.starts_with('-') {
                println!("{}", line.red());
            } else if line.starts_with('+') {
                println!("{}", line.green());
            } else {
                println!("{line}");
            }
        }
    }

    /// Strips noisy assembler metadata directives and collapses consecutive blank lines to at most two newlines.
    pub fn clean_assembly(asm: &str) -> String {
        let mut kept: Vec<&str> = Vec::new();
        let mut blank_run: usize = 0;

        for line in asm.lines() {
            let trimmed = line.trim_start();
            if Self::is_noisy_assembly_line(trimmed) {
                continue;
            }

            if trimmed.is_empty() {
                if !kept.is_empty() && blank_run == 0 {
                    blank_run = 1;
                    kept.push("");
                }
            } else {
                blank_run = 0;
                kept.push(line);
            }
        }

        while matches!(kept.last(), Some(last) if last.is_empty()) {
            kept.pop();
        }

        if kept.is_empty() {
            return String::new();
        }

        let mut cleaned = kept.join("\n");
        if asm.ends_with('\n') {
            cleaned.push('\n');
        }
        cleaned
    }

    /// Returns `true` when `trimmed` is a noisy compiler metadata directive that should be stripped.
    fn is_noisy_assembly_line(trimmed: &str) -> bool {
        trimmed.starts_with(".cfi_")
            || Self::has_directive_prefix(trimmed, ".file")
            || Self::has_directive_prefix(trimmed, ".loc")
            || Self::has_directive_prefix(trimmed, ".ident")
            || Self::has_directive_prefix(trimmed, ".addrsig")
            || Self::has_directive_prefix(trimmed, ".addrsig_sym")
            || Self::has_directive_prefix(trimmed, ".size")
            || Self::has_directive_prefix(trimmed, ".type")
            || trimmed.starts_with(".section .note.")
            || trimmed.starts_with(".section\t.note.")
    }

    /// Checks whether `line` begins with `directive` followed by whitespace or end-of-line.
    fn has_directive_prefix(line: &str, directive: &str) -> bool {
        match line.strip_prefix(directive) {
            Some(rest) => rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t'),
            None => false,
        }
    }

    /// Demangles C++ symbols in `asm` via `c++filt`, warning and returning `asm` unchanged on failure.
    pub fn demangle_assembly(asm: &str) -> String {
        if asm.is_empty() {
            return String::new();
        }

        let mut child = match Command::new("c++filt")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(_) => {
                Ui::warn("c++filt not found on PATH; keeping mangled symbols");
                return asm.to_string();
            }
        };

        let stdin = child.stdin.take();
        let (output_res, write_err) = std::thread::scope(|scope| {
            let writer = scope.spawn(move || match stdin {
                Some(mut pipe) => pipe.write_all(asm.as_bytes()).is_err(),
                None => false,
            });
            let output_res = child.wait_with_output();
            let write_err = writer.join().unwrap_or(true);
            (output_res, write_err)
        });

        let output = match output_res {
            Ok(output) if !write_err && output.status.success() => output,
            _ => {
                Ui::warn("c++filt failed; keeping mangled symbols");
                return asm.to_string();
            }
        };

        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Computes a unified diff between `left` and `right` using system `diff -u` or pure-Rust LCS fallback.
    pub fn diff_assembly(left: &str, right: &str, left_label: &str, right_label: &str) -> String {
        if left == right {
            return String::new();
        }

        let left_path = Self::unique_temp_path("peek_diff_left", "s");
        let right_path = Self::unique_temp_path("peek_diff_right", "s");
        let _guard = TempFileGuard::new(vec![left_path.clone(), right_path.clone()]);

        if fs::write(&left_path, left).is_err() || fs::write(&right_path, right).is_err() {
            return Self::diff_assembly_fallback(left, right, left_label, right_label);
        }

        let output = Command::new("diff")
            .args(["-u", "--label", left_label, "--label", right_label])
            .arg(&left_path)
            .arg(&right_path)
            .output();

        match output {
            Ok(out) if matches!(out.status.code(), Some(0) | Some(1)) => {
                String::from_utf8_lossy(&out.stdout).into_owned()
            }
            _ => Self::diff_assembly_fallback(left, right, left_label, right_label),
        }
    }

    /// Computes a unified diff in pure Rust using longest common subsequence line alignment.
    pub fn diff_assembly_fallback(
        left: &str,
        right: &str,
        left_label: &str,
        right_label: &str,
    ) -> String {
        if left == right {
            return String::new();
        }

        let left_lines: Vec<&str> = left.lines().collect();
        let right_lines: Vec<&str> = right.lines().collect();
        let ops = Self::build_diff_ops(&left_lines, &right_lines);
        Self::format_unified_hunks(&ops, left_label, right_label)
    }

    /// Builds a line-level edit script between `left_lines` and `right_lines` via prefix/suffix trimming and LCS DP.
    fn build_diff_ops<'a>(left_lines: &[&'a str], right_lines: &[&'a str]) -> Vec<DiffOp<'a>> {
        let mut prefix_len = 0;
        while prefix_len < left_lines.len()
            && prefix_len < right_lines.len()
            && left_lines[prefix_len] == right_lines[prefix_len]
        {
            prefix_len += 1;
        }

        let mut suffix_len = 0;
        while suffix_len < left_lines.len() - prefix_len
            && suffix_len < right_lines.len() - prefix_len
            && left_lines[left_lines.len() - 1 - suffix_len]
                == right_lines[right_lines.len() - 1 - suffix_len]
        {
            suffix_len += 1;
        }

        let mid_left = &left_lines[prefix_len..left_lines.len() - suffix_len];
        let mid_right = &right_lines[prefix_len..right_lines.len() - suffix_len];
        let m = mid_left.len();
        let n = mid_right.len();
        let cols = n + 1;
        let mut dp = vec![0u32; (m + 1) * cols];

        for i in (0..m).rev() {
            for j in (0..n).rev() {
                if mid_left[i] == mid_right[j] {
                    dp[i * cols + j] = dp[(i + 1) * cols + (j + 1)] + 1;
                } else {
                    let down = dp[(i + 1) * cols + j];
                    let right = dp[i * cols + (j + 1)];
                    dp[i * cols + j] = down.max(right);
                }
            }
        }

        let mut ops = Vec::with_capacity(left_lines.len() + right_lines.len());
        for line in &left_lines[..prefix_len] {
            ops.push(DiffOp::Equal(line));
        }

        let mut i = 0;
        let mut j = 0;
        while i < m && j < n {
            if mid_left[i] == mid_right[j] {
                ops.push(DiffOp::Equal(mid_left[i]));
                i += 1;
                j += 1;
            } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
                ops.push(DiffOp::Delete(mid_left[i]));
                i += 1;
            } else {
                ops.push(DiffOp::Insert(mid_right[j]));
                j += 1;
            }
        }
        while i < m {
            ops.push(DiffOp::Delete(mid_left[i]));
            i += 1;
        }
        while j < n {
            ops.push(DiffOp::Insert(mid_right[j]));
            j += 1;
        }

        for line in &left_lines[left_lines.len() - suffix_len..] {
            ops.push(DiffOp::Equal(line));
        }

        ops
    }

    /// Groups `ops` into unified diff hunks with 3 lines of context and formats `---`/`+++`/`@@` headers.
    fn format_unified_hunks(ops: &[DiffOp<'_>], left_label: &str, right_label: &str) -> String {
        const CONTEXT: usize = 3;

        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for (idx, op) in ops.iter().enumerate() {
            if matches!(op, DiffOp::Equal(_)) {
                continue;
            }
            let win_start = idx.saturating_sub(CONTEXT);
            let win_end = (idx + CONTEXT + 1).min(ops.len());
            match ranges.last_mut() {
                Some(last) if last.1 >= win_start => {
                    last.1 = win_end;
                    continue;
                }
                _ => {}
            }
            ranges.push((win_start, win_end));
        }

        if ranges.is_empty() {
            return String::new();
        }

        let mut left_at = Vec::with_capacity(ops.len() + 1);
        let mut right_at = Vec::with_capacity(ops.len() + 1);
        let mut l_pos = 0usize;
        let mut r_pos = 0usize;
        left_at.push(l_pos);
        right_at.push(r_pos);
        for op in ops {
            match op {
                DiffOp::Equal(_) => {
                    l_pos += 1;
                    r_pos += 1;
                }
                DiffOp::Delete(_) => {
                    l_pos += 1;
                }
                DiffOp::Insert(_) => {
                    r_pos += 1;
                }
            }
            left_at.push(l_pos);
            right_at.push(r_pos);
        }

        let mut out = String::new();
        out.push_str(&format!("--- {left_label}\n+++ {right_label}\n"));

        for (h_start, h_end) in ranges {
            let l_count = left_at[h_end] - left_at[h_start];
            let r_count = right_at[h_end] - right_at[h_start];
            let l_start = if l_count == 0 {
                left_at[h_start]
            } else {
                left_at[h_start] + 1
            };
            let r_start = if r_count == 0 {
                right_at[h_start]
            } else {
                right_at[h_start] + 1
            };
            out.push_str(&format!(
                "@@ -{l_start},{l_count} +{r_start},{r_count} @@\n"
            ));

            for op in &ops[h_start..h_end] {
                match op {
                    DiffOp::Equal(line) => {
                        out.push(' ');
                        out.push_str(line);
                        out.push('\n');
                    }
                    DiffOp::Delete(line) => {
                        out.push('-');
                        out.push_str(line);
                        out.push('\n');
                    }
                    DiffOp::Insert(line) => {
                        out.push('+');
                        out.push_str(line);
                        out.push('\n');
                    }
                }
            }
        }

        out
    }

    /// Generates a unique temporary file path in `std::env::temp_dir()` for internal compiler helpers.
    fn unique_temp_path(tag: &str, ext: &str) -> PathBuf {
        let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("argonaut_{tag}_{}_{seq}.{ext}", std::process::id()))
    }

    /// Prints build section header and source/compiler metadata to the terminal UI.
    fn print_metadata(section: &str, file: &Path, compiler: &str, std_version: u32) {
        Ui::section(section);
        Ui::meta("source", file.display());
        Ui::meta("compiler", compiler);

        if Self::is_assembly(file) {
            let arch = Self::target_architecture(compiler)
                .map(|a| Self::format_arch(&a))
                .unwrap_or_else(|_| "Unknown".to_string());
            Ui::meta("type", format!("{} ASM", arch));
        } else {
            Ui::meta("std", format!("C++{}", std_version));
        }
    }

    /// Returns `true` when `file` has a `.s` or `.asm` extension.
    pub fn is_assembly(file: &Path) -> bool {
        file.extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.to_lowercase())
            .is_some_and(|ext| ext == "s" || ext == "asm")
    }

    /// Returns `true` when `file` has a `.cpp`, `.s`, or `.asm` extension.
    pub fn is_compilable_source(file: &Path) -> bool {
        let is_cpp = file
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cpp"));
        is_cpp || Self::is_assembly(file)
    }

    /// Compiles `.cpp`, `.s`, or `.asm` source files via [`Self::build`] or verifies an existing binary.
    pub(crate) fn prepare_executable(
        path: &Path,
        config: &crate::config::settings::Configuration,
    ) -> Result<PathBuf> {
        if Self::is_compilable_source(path) {
            let include_dirs = PathUtilities::get_include_dirs(&[], config, path);
            let args = BuildArguments::new()
                .file(path)
                .includes(&include_dirs)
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

    /// Queries `<compiler_cmd> -dumpmachine` and extracts the leading architecture component.
    pub fn target_architecture(compiler_cmd: &str) -> Result<String> {
        let mut command = Self::compiler_command(compiler_cmd)?;
        command.arg("-dumpmachine");

        let output = command
            .output()
            .context("Failed to probe compiler architecture")?;

        if !output.status.success() {
            anyhow::bail!("Compiler failed to report target machine");
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let triple = stdout.trim();

        if triple.is_empty() {
            anyhow::bail!("Compiler returned empty target triple");
        }

        let arch = triple.split('-').next().unwrap_or(triple);
        Ok(arch.to_string())
    }

    /// Normalizes a target triple architecture name for display.
    pub fn format_arch(arch: &str) -> String {
        match arch.to_lowercase().as_str() {
            "x86_64" | "amd64" => "x86_64".to_string(),
            "i386" | "i486" | "i586" | "i686" | "x86" => "x86".to_string(),
            "aarch64" | "arm64" => "AArch64".to_string(),
            "arm" | "armv7" | "armv7l" | "armv7hl" => "ARM".to_string(),
            "riscv64" => "RISC-V 64".to_string(),
            "riscv32" => "RISC-V 32".to_string(),
            "wasm32" => "WebAssembly".to_string(),
            other => other.to_string(),
        }
    }

    /// Ensures the `.argo` cache directory exists beside `file` and returns its path.
    fn setup_cache(file: &Path) -> Result<PathBuf> {
        let layout = ProjectLayout::from_source_file(file);
        let directory = layout.cache_dir();
        if !directory.exists() {
            match Self::create_directory(&directory) {
                Ok(()) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(directory)
    }

    /// Returns the expected `.argo/<stem>.out` binary path for `file`.
    pub fn binary_path(file: &Path) -> PathBuf {
        let layout = ProjectLayout::from_source_file(file);
        let file_stem = file.file_stem().unwrap_or_default().to_string_lossy();
        layout.binary(&file_stem)
    }

    /// Ranks a candidate RISC-V C++ compiler binary name, preferring 64-bit Linux/glibc toolchains.
    pub fn rank_cross_compiler(name: &str) -> Option<u8> {
        let is_cpp = name.ends_with("-g++") || name.ends_with("-c++");
        if !is_cpp {
            return None;
        }

        let is_linux = name.contains("linux") || name.contains("glibc");
        if name.starts_with("riscv64-") {
            if is_linux { Some(3) } else { Some(2) }
        } else if name.starts_with("riscv32-") {
            if is_linux { Some(1) } else { Some(0) }
        } else {
            None
        }
    }

    /// Checks whether `path` resolves to an existing regular file with executable permissions.
    fn is_executable_file(path: &Path) -> bool {
        let meta = match fs::metadata(path) {
            Ok(meta) => meta,
            Err(_) => return false,
        };
        if !meta.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            true
        }
    }

    /// Selects the highest-ranked executable RISC-V C++ compiler across `search_dirs`.
    fn select_cross_compiler(
        base_compiler: &str,
        search_dirs: impl Iterator<Item = PathBuf>,
    ) -> String {
        if base_compiler.contains("clang") {
            return format!("{} --target=riscv64", base_compiler);
        }

        let mut best: Option<(u8, String)> = None;

        for directory in search_dirs {
            let entries = match fs::read_dir(directory) {
                Ok(entries) => entries,
                Err(_) => continue,
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let rank = match Self::rank_cross_compiler(&name) {
                    Some(rank) => rank,
                    None => continue,
                };
                if !Self::is_executable_file(&entry.path()) {
                    continue;
                }
                let should_replace = match &best {
                    Some((best_rank, _)) => rank > *best_rank,
                    None => true,
                };
                if should_replace {
                    best = Some((rank, name));
                }
            }
        }

        match best {
            Some((_, name)) => name,
            None => "riscv64-linux-gnu-g++".to_string(),
        }
    }

    /// Resolves a RISC-V C++ cross-compiler command for `base_compiler` from `PATH`.
    pub fn cross_compiler(base_compiler: &str) -> String {
        if base_compiler.contains("clang") {
            return format!("{} --target=riscv64", base_compiler);
        }

        match std::env::var("PATH") {
            Ok(path) => Self::select_cross_compiler(base_compiler, std::env::split_paths(&path)),
            Err(_) => "riscv64-linux-gnu-g++".to_string(),
        }
    }

    /// Probes and caches per-compiler support for address and undefined-behavior sanitizers.
    fn has_sanitizers(compiler_cmd: &str) -> bool {
        let cache = HAS_SANITIZERS.get_or_init(|| Mutex::new(HashMap::new()));

        {
            let guard = match cache.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            if let Some(&supported) = guard.get(compiler_cmd) {
                return supported;
            }
        }

        let supported = Self::run_sanitizer_probe(compiler_cmd);

        let mut guard = match cache.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.insert(compiler_cmd.to_string(), supported);
        supported
    }

    /// Constructs the base compiler `Command` with standard, warning, PCH, include, and mode flags.
    fn create_base(args: &BuildArguments, color_diagnostics: bool) -> Result<Command> {
        let mut command = Self::compiler_command(&args.compiler_cmd)?;
        let is_assembly = Self::is_assembly(&args.file);

        Self::apply_build_flags(
            &mut command,
            args.std_version,
            &args.mode,
            args.debug,
            &args.compiler_cmd,
            color_diagnostics,
            is_assembly,
        );

        if args.pch && !is_assembly && PchManager::uses_bits_stdc(&args.file) {
            let sanitizers = args.debug && Self::has_sanitizers(&args.compiler_cmd);
            if let Some(pch_flags) = PchManager::prepare(args, sanitizers, None) {
                command.args(pch_flags);
            }
        }

        Self::include_dirs(&mut command, &args.include_dirs);
        Self::print_mode_metadata(args.debug, &args.mode, &args.compiler_cmd, is_assembly);

        Ok(command)
    }

    /// Writes `BuildMetadata` JSON for `args` into `.argo/<stem>.meta.json`.
    pub fn write_build_meta(args: &BuildArguments, sanitizers: bool) -> Result<()> {
        let stem = args.file.file_stem().unwrap_or_default().to_string_lossy();
        let layout = ProjectLayout::from_source_file(&args.file);
        let meta_path = layout.build_meta(&stem);

        if let Some(parent) = meta_path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!(
                    "Failed to create build metadata directory: {}",
                    parent.display()
                )
            })?;
        }

        let source_path = args
            .file
            .canonicalize()
            .unwrap_or_else(|_| args.file.clone());
        let source_mtime_secs = fs::metadata(&args.file)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|mtime| mtime.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs())
            .unwrap_or(0);

        let metadata = BuildMetadata {
            source_path,
            source_mtime_secs,
            compiler: args.compiler_cmd.clone(),
            std_version: args.std_version,
            mode: args.mode.clone(),
            debug: args.debug,
            sanitizers,
            include_dirs: args.include_dirs.clone(),
        };

        let json = serde_json::to_string_pretty(&metadata)
            .context("Failed to serialize build metadata")?;
        fs::write(&meta_path, json).with_context(|| {
            format!("Failed to write build metadata to {}", meta_path.display())
        })?;
        Ok(())
    }

    /// Reads and deserializes `BuildMetadata` associated with `binary`, returning `None` if missing or invalid.
    pub fn read_build_meta(binary: &Path) -> Option<BuildMetadata> {
        let stem = binary.file_stem()?.to_string_lossy();
        let meta_path = ProjectLayout::from_binary(binary).build_meta(&stem);
        let contents = fs::read_to_string(meta_path).ok()?;
        serde_json::from_str(&contents).ok()
    }

    /// Returns `Some(source_path)` if the source file for `binary` exists and is strictly newer than `binary`.
    pub fn is_binary_stale(binary: &Path) -> Option<PathBuf> {
        let stem = binary.file_stem()?.to_string_lossy();
        let source_path = match Self::read_build_meta(binary) {
            Some(meta) => meta.source_path,
            None => ProjectLayout::from_binary(binary).source_file(&stem),
        };

        if !source_path.exists() {
            return None;
        }

        let source_meta = fs::metadata(&source_path).ok()?;
        let binary_meta = fs::metadata(binary).ok()?;
        let source_mtime = source_meta.modified().ok()?;
        let binary_mtime = binary_meta.modified().ok()?;

        if source_mtime > binary_mtime {
            Some(source_path)
        } else {
            None
        }
    }

    /// Executes `command` either with diagnostic file logging or direct terminal output.
    fn run_build_command(command: &mut Command, args: &BuildArguments) -> Result<()> {
        if args.log_file {
            let layout = ProjectLayout::from_source_file(&args.file);
            let target = args.file.file_stem().unwrap_or_default().to_string_lossy();
            let error_file = layout.error_log(&target);
            Self::logged_execution(command, &args.compiler_cmd, &error_file)
        } else {
            Self::standard_execution(command, &args.compiler_cmd)
        }
    }

    /// Compiles `args.file` into `.argo/<stem>.out` and records `.argo/<stem>.meta.json`.
    pub fn build(args: BuildArguments) -> Result<PathBuf> {
        Self::validate_target(&args.file)?;
        let _cache_directory = Self::setup_cache(&args.file)?;
        let out_binary = Self::binary_path(&args.file);

        let mut command = Self::create_base(&args, !args.log_file)?;

        println!();
        command.arg(&args.file).arg("-o").arg(&out_binary);

        Self::run_build_command(&mut command, &args)?;

        let sanitizers = args.debug
            && !Self::is_assembly(&args.file)
            && Self::has_sanitizers(&args.compiler_cmd);
        Self::write_build_meta(&args, sanitizers)?;

        Ok(out_binary)
    }

    /// Generates assembly output for `args.file` to `out` or `<stem>.s`.
    pub fn peek(args: BuildArguments, out: Option<&Path>) -> Result<PathBuf> {
        Self::validate_target(&args.file)?;
        let _cache_directory = Self::setup_cache(&args.file)?;

        if Self::is_assembly(&args.file) {
            anyhow::bail!("Cannot peek assembly output of a pure assembly file.");
        }

        let output_file = match out {
            Some(path) => path.to_path_buf(),
            None => args.file.with_extension("s"),
        };

        let mut command = Self::create_base(&args, !args.log_file)?;

        println!();
        command
            .arg("-S")
            .arg(&args.file)
            .arg("-o")
            .arg(&output_file);

        Self::run_build_command(&mut command, &args)?;

        Ui::ok(format!(
            "assembly output written to {}",
            output_file.display()
        ));
        Ok(output_file)
    }

    /// Resolves a target query (exact path, stem, fuzzy match, or newest binary) to a binary path and display label.
    pub fn resolve_test_target(query: Option<&str>) -> Result<(PathBuf, String)> {
        let candidates = FuzzyMatching::find_candidates()?;

        if candidates.is_empty() {
            anyhow::bail!("No compiled binaries found in local tree. Run 'argo build' first.");
        }

        let query_str = match query {
            Some(query) if !query.trim().is_empty() => query.trim(),
            _ => {
                let best = candidates
                    .into_iter()
                    .max_by_key(|candidate| candidate.mtime)
                    .unwrap();
                return Ok((best.path, format!("{} (auto-selected newest)", best.stem)));
            }
        };

        let as_path = Path::new(query_str);
        if as_path.exists() {
            let binary = Self::binary_path(as_path);
            if binary.exists() {
                return Ok((binary, query_str.to_string()));
            }
        }

        let clean_stem = query_str
            .strip_suffix(".cpp")
            .or_else(|| query_str.strip_suffix(".s"))
            .or_else(|| query_str.strip_suffix(".asm"))
            .unwrap_or(query_str);

        let matches = candidates
            .iter()
            .find(|candidate| candidate.stem == clean_stem);

        if let Some(matched) = matches {
            return Ok((matched.path.clone(), matched.stem.clone()));
        }

        FuzzyMatching::fuzzy_match(clean_stem, candidates)
    }

    /// Matches `query_stem` against explicit `(path, stem)` candidates using Jaro-Winkler similarity.
    pub fn fuzzy_match_candidates(
        query_stem: &str,
        candidates: Vec<(PathBuf, String)>,
    ) -> Result<(PathBuf, String)> {
        let mtime = std::time::SystemTime::UNIX_EPOCH;
        let entries = candidates
            .into_iter()
            .map(|(path, stem)| MatchCandidate { mtime, path, stem })
            .collect();
        FuzzyMatching::fuzzy_match(query_stem, entries)
    }

    /// Creates the `.argo` cache directory and writes a catch-all `.gitignore`.
    fn create_directory(directory: &PathBuf) -> Result<()> {
        let create_result = fs::create_dir_all(directory);
        if create_result.is_err() {
            let error_str = String::from("Failed to create .argo cache directory");
            return Err(anyhow::anyhow!(error_str));
        }

        let gitignore = directory.join(".gitignore");
        let write_result = fs::write(gitignore, "*\n");
        if write_result.is_err() {
            let error_str = String::from("Failed to write .gitignore in cache.");
            return Err(anyhow::anyhow!(error_str));
        }

        Ok(())
    }

    /// Spawns [`Self::sanitizer_probe`], feeds a minimal `main` translation unit on stdin, and
    /// returns whether compiling and linking with sanitizers succeeds.
    fn run_sanitizer_probe(compiler_cmd: &str) -> bool {
        let mut command = match Self::sanitizer_probe(compiler_cmd) {
            Ok(command) => command,
            Err(_) => return false,
        };

        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(_) => return false,
        };

        if let Some(mut stdin) = child.stdin.take() {
            let write_result = stdin.write_all(b"int main() {}\n");
            drop(stdin);
            if write_result.is_err() {
                let _ = child.wait();
                return false;
            }
        }

        match child.wait() {
            Ok(status) => status.success(),
            Err(_) => false,
        }
    }

    /// Builds a probe command testing whether `compiler_cmd` supports `-fsanitize=address,undefined`.
    fn sanitizer_probe(compiler_cmd: &str) -> Result<Command> {
        let mut command = Self::compiler_command(compiler_cmd)?;
        command.args(Self::SANITIZER_PROBE_FLAGS);
        command.stdin(Stdio::piped());
        command.stdout(Stdio::null());
        command.stderr(Stdio::null());
        Ok(command)
    }

    /// Applies language standard, warning, diagnostic color, and optimization/sanitizer flags to `command`.
    pub(crate) fn apply_build_flags(
        command: &mut Command,
        std_version: u32,
        mode: &str,
        debug: bool,
        compiler_cmd: &str,
        color_diagnostics: bool,
        is_assembly: bool,
    ) {
        Self::common_flags(command, std_version, color_diagnostics, is_assembly);

        if debug {
            Self::apply_debug_flags(command, compiler_cmd, is_assembly);
        } else {
            Self::apply_release_flags(command, mode);
        }
    }

    /// Appends language standard, warning, and diagnostic color flags to `command`.
    fn common_flags(
        command: &mut Command,
        std_version: u32,
        color_diagnostics: bool,
        is_assembly: bool,
    ) {
        if !is_assembly {
            command.arg(format!("-std=c++{}", std_version));
            command.args(Self::WARNING_FLAGS);
        }

        if color_diagnostics {
            command.arg("-fdiagnostics-color=always");
        }
    }

    /// Appends `-I <dir>` flags for every include directory in `include_dirs`.
    fn include_dirs(command: &mut Command, include_dirs: &[PathBuf]) {
        for directory in include_dirs {
            command.arg("-I").arg(directory);
        }
    }

    /// Applies debug optimization flags and enables sanitizers for C++ targets when supported.
    fn apply_debug_flags(command: &mut Command, compiler_cmd: &str, is_assembly: bool) {
        command.args(Self::DEBUG_FLAGS);

        if !is_assembly && Self::has_sanitizers(compiler_cmd) {
            command.args(Self::SANITIZER_FLAGS);
        }
    }

    /// Applies release optimization flags according to `mode` (`ofast`, `o3`, or default `-O2`).
    fn apply_release_flags(command: &mut Command, mode: &str) {
        match mode {
            "ofast" => {
                for arg in Self::OPTIMISED_BREAKING {
                    command.arg(arg);
                }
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
    fn print_mode_metadata(debug: bool, mode: &str, compiler_cmd: &str, is_assembly: bool) {
        if debug {
            if is_assembly {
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
    fn compiler_binary(compiler_cmd: &str) -> Result<&str> {
        match compiler_cmd.split_whitespace().next() {
            Some(command) => Ok(command),
            None => {
                let error_string = String::from("Compiler command cannot be empty");
                Err(anyhow::anyhow!(error_string))
            }
        }
    }

    /// Parses `compiler_cmd` into a `Command` pre-populated with any trailing base flags.
    pub(crate) fn compiler_command(compiler_cmd: &str) -> Result<Command> {
        let compiler = Self::compiler_binary(compiler_cmd)?;
        let mut command = Command::new(compiler);
        let args = compiler_cmd.split_whitespace().skip(1);
        command.args(args);
        Ok(command)
    }

    /// Runs `command`, writes combined stdout/stderr to `error_file`, and summarizes diagnostics.
    fn logged_execution(
        command: &mut Command,
        compiler_cmd: &str,
        error_file: &Path,
    ) -> Result<()> {
        let output = match command.output() {
            Ok(output) => output,
            Err(_) => {
                let error_string = format!(
                    "Failed to invoke '{}'. Is it installed?",
                    Self::compiler_binary(compiler_cmd)?
                );
                return Err(anyhow::anyhow!(error_string));
            }
        };

        let mut combined_output = Vec::new();
        combined_output.extend_from_slice(&output.stdout);
        combined_output.extend_from_slice(&output.stderr);
        fs::write(error_file, combined_output).context("Failed to write error log file")?;

        let stderr_str = String::from_utf8_lossy(&output.stderr);
        let diagnostics = Self::parse_diagnostics(&stderr_str);

        if !output.status.success() {
            let mut err_str = format!(
                "compilation failed: {} errors, {} warnings",
                diagnostics.errors, diagnostics.warnings
            );

            if let Some(err_msg) = diagnostics.first {
                let colorised_msg = err_msg.trim().red();
                let dimmed_arrow = "↳".dimmed();
                err_str.push_str(&format!("\n {} {}", dimmed_arrow, colorised_msg));
            }

            let full_log = format!("full log saved to {}", error_file.display()).dimmed();
            err_str.push_str(&format!("\n {} {}", "".cyan(), full_log));

            Err(anyhow::anyhow!(err_str))
        } else if diagnostics.warnings > 0 {
            Ui::warn(format!(
                "compiled successfully with {} warnings",
                diagnostics.warnings
            ));
            Ui::info(format!("details saved to {}", error_file.display()));
            Ok(())
        } else {
            Ui::ok("compiled successfully");
            Ok(())
        }
    }

    /// Runs `command` with inherited stdio and prints a success message on zero exit status.
    fn standard_execution(command: &mut Command, compiler_cmd: &str) -> Result<()> {
        Self::execute_command(command, compiler_cmd)?;
        Ui::ok("compiled successfully");
        Ok(())
    }

    /// Counts errors and warnings and captures the first error line from `stderr`.
    fn parse_diagnostics(stderr: &str) -> CompilerDiagnostics {
        let mut errors: usize = 0;
        let mut warnings: usize = 0;
        let mut first = None;

        for line in stderr.lines() {
            let lowered = line.to_lowercase();
            if lowered.contains("error:") || lowered.contains("fatal error:") {
                errors += 1;
                if first.is_none() {
                    let line_string = line.trim().to_string();
                    first = Some(line_string);
                }
            } else if lowered.contains("warning:") {
                warnings += 1;
            }
        }

        CompilerDiagnostics {
            errors,
            warnings,
            first,
        }
    }

    /// Verifies that `file` points to an existing regular file rather than a directory or missing path.
    fn validate_target(file: &Path) -> Result<()> {
        if !file.is_file() {
            anyhow::bail!(
                "Invalid target: '{}' is a directory or does not exist",
                file.display()
            );
        }
        Ok(())
    }

    /// Executes `command` and maps spawn or non-zero exit failures into contextual errors.
    fn execute_command(command: &mut Command, compiler_cmd: &str) -> Result<()> {
        let status = command.status().map_err(|_| {
            let binary = Self::compiler_binary(compiler_cmd).unwrap_or_default();
            anyhow::anyhow!("Failed to invoke '{binary}'. Is it installed?")
        })?;

        if !status.success() {
            return Err(anyhow::anyhow!("compilation failed ({status})"));
        }

        Ok(())
    }
}

/// Discovered compiled `.out` binary candidate with its stem and modification time.
struct MatchCandidate {
    /// Binary file modification timestamp used for newest-target auto-selection.
    mtime: std::time::SystemTime,
    /// Full path to the `.argo/<stem>.out` binary.
    path: PathBuf,
    /// Filename stem of the compiled binary.
    stem: String,
}

/// Discovers local compiled binaries and ranks fuzzy stem matches using Jaro-Winkler distance.
struct FuzzyMatching;

impl FuzzyMatching {
    /// Minimum Jaro-Winkler similarity score required for a candidate to be considered.
    const JARO_WRINKLER_THRESHOLD: f64 = 0.65;
    /// Minimum top-candidate similarity required to accept a fuzzy match automatically.
    const UPPER_JARO_WRINKLER_THRESHOLD: f64 = 0.72;
    /// Minimum score gap required between the top two candidates to avoid ambiguity errors.
    const RUNNER_UP_DISAMBIGUATION: f64 = 0.05;

    /// Scans `.argo` cache directories in the current directory and immediate subdirectories for `.out` binaries.
    pub fn find_candidates() -> Result<Vec<MatchCandidate>> {
        let current_directory = std::env::current_dir()?;
        let mut candidates: Vec<MatchCandidate> = Vec::new();

        let mut check_directory = |directory: &Path| -> Result<()> {
            let layout = ProjectLayout::new(directory);
            let argo_directory = layout.cache_dir();

            if !argo_directory.exists() || !argo_directory.is_dir() {
                return Ok(());
            }

            let entries = fs::read_dir(&argo_directory).map_err(|_| {
                let error_string =
                    format!("Could not read entries from {}", argo_directory.display());
                anyhow::anyhow!(error_string)
            })?;

            for entry in entries.flatten() {
                let path = entry.path();
                if !path.extension().is_some_and(|ext| ext == "out") {
                    continue;
                }
                let meta = match entry.metadata() {
                    Ok(meta) => meta,
                    Err(_) => continue,
                };
                let mtime = match meta.modified() {
                    Ok(mtime) => mtime,
                    Err(_) => continue,
                };
                let stem = path
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                candidates.push(MatchCandidate { mtime, path, stem });
            }
            Ok(())
        };

        check_directory(&current_directory)?;
        if let Ok(entries) = fs::read_dir(&current_directory) {
            for entry in entries.flatten() {
                if entry.path().is_dir() && entry.file_name() != ".argo" {
                    check_directory(&entry.path())?;
                }
            }
        }

        Ok(candidates)
    }

    /// Selects the closest candidate to `query_stem`, failing on missing or ambiguous runner-up matches.
    pub fn fuzzy_match(
        query_stem: &str,
        candidates: Vec<MatchCandidate>,
    ) -> Result<(PathBuf, String)> {
        let mut scored = Vec::new();
        let query_lowered = query_stem.to_lowercase();

        for candidate in candidates {
            let score = strsim::jaro_winkler(&query_lowered, &candidate.stem.to_lowercase());
            if score >= Self::JARO_WRINKLER_THRESHOLD {
                scored.push((score, candidate));
            }
        }

        let compare = |first: &(f64, MatchCandidate), second: &(f64, MatchCandidate)| {
            second
                .0
                .partial_cmp(&first.0)
                .unwrap_or(std::cmp::Ordering::Equal)
        };

        scored.sort_by(compare);

        match scored.as_slice() {
            [(best_score, best_candidate), ..]
                if *best_score >= Self::UPPER_JARO_WRINKLER_THRESHOLD =>
            {
                if let Some(runner_up) = scored.get(1) {
                    let within = (best_score - runner_up.0).abs() < Self::RUNNER_UP_DISAMBIGUATION;

                    if within {
                        anyhow::bail!(
                            "Ambiguous target '{query_stem}'. Did you mean '{}' ({:.0}%) or '{}' ({:.0}%)?",
                            best_candidate.stem,
                            best_score * 100.0,
                            runner_up.1.stem,
                            runner_up.0 * 100.0,
                        );
                    }
                }

                Ok((
                    best_candidate.path.clone(),
                    format!(
                        "{} (jaro-winkler {:.0}%)",
                        best_candidate.stem,
                        best_score * 100.0
                    ),
                ))
            }
            _ => anyhow::bail!("No compiled binary close to '{query_stem}' found."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    /// Temporary directory guard that deletes its directory tree on drop.
    struct TempWorkspace {
        /// Filesystem path of the temporary test workspace.
        path: PathBuf,
    }

    impl TempWorkspace {
        /// Creates a uniquely named temporary directory under `std::env::temp_dir()`.
        fn new(label: &str) -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "argonaut_compiler_test_{label}_{}_{}",
                std::process::id(),
                unique
            ));
            fs::create_dir_all(&path).expect("failed to create temp test workspace");
            Self { path }
        }
    }

    impl Drop for TempWorkspace {
        /// Removes the temporary workspace directory tree.
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    /// Creates a file inside `dir` and marks it executable on Unix when `executable` is true.
    fn create_tool_entry(dir: &Path, name: &str, executable: bool) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, "#!/bin/sh\n").expect("failed to write dummy tool");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if executable { 0o755 } else { 0o644 };
            fs::set_permissions(&path, fs::Permissions::from_mode(mode))
                .expect("failed to set dummy tool permissions");
        }
        path
    }

    /// Verifies `write_build_meta` and `read_build_meta` round-trip all fields accurately.
    #[test]
    fn build_metadata_round_trip() {
        let workspace = TempWorkspace::new("meta_round_trip");
        let source = workspace.path.join("solution.cpp");
        fs::write(&source, "int main() { return 0; }\n").expect("failed to write source");

        let binary = ProjectLayout::from_source_file(&source).binary("solution");
        let args = BuildArguments::new()
            .file(&source)
            .includes(&[workspace.path.join("include")])
            .cmd("g++")
            .std(20)
            .debug(true)
            .mode("");

        Compiler::write_build_meta(&args, true).expect("failed to write build metadata");

        let meta = Compiler::read_build_meta(&binary).expect("expected readable build metadata");
        assert_eq!(
            meta.source_path,
            source.canonicalize().expect("failed to canonicalize")
        );
        assert_eq!(meta.compiler, "g++");
        assert_eq!(meta.std_version, 20);
        assert_eq!(meta.mode, "");
        assert!(meta.debug);
        assert!(meta.sanitizers);
        assert_eq!(meta.include_dirs, vec![workspace.path.join("include")]);
        assert!(meta.source_mtime_secs > 0);
    }

    /// Verifies `is_binary_stale` detects newer sources, respects fresh binaries, and falls back when metadata is absent.
    #[test]
    fn is_binary_stale_checks_mtimes_and_falls_back() {
        let workspace = TempWorkspace::new("stale_check");
        let source = workspace.path.join("solve.cpp");
        fs::write(&source, "int main() { return 0; }\n").expect("failed to write source");

        let layout = ProjectLayout::from_source_file(&source);
        fs::create_dir_all(layout.cache_dir()).expect("failed to create cache dir");
        let binary = layout.binary("solve");
        fs::write(&binary, "binary").expect("failed to write binary");

        let older = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let newer = UNIX_EPOCH + Duration::from_secs(1_700_000_100);

        fs::File::options()
            .write(true)
            .open(&source)
            .expect("open source")
            .set_modified(older)
            .expect("set source mtime");
        fs::File::options()
            .write(true)
            .open(&binary)
            .expect("open binary")
            .set_modified(newer)
            .expect("set binary mtime");

        assert_eq!(Compiler::is_binary_stale(&binary), None);

        fs::File::options()
            .write(true)
            .open(&source)
            .expect("open source")
            .set_modified(newer + Duration::from_secs(10))
            .expect("set newer source mtime");

        assert_eq!(Compiler::is_binary_stale(&binary), Some(source.clone()));

        let args = BuildArguments::new().file(&source).cmd("g++").std(20);
        Compiler::write_build_meta(&args, false).expect("write build metadata");

        let canonical_source = source.canonicalize().expect("canonical source");
        assert_eq!(Compiler::is_binary_stale(&binary), Some(canonical_source));
    }

    /// Verifies per-compiler sanitizer caching isolates failures for bogus commands from real compilers.
    #[test]
    fn has_sanitizers_caches_per_compiler_command() {
        assert!(!Compiler::has_sanitizers(
            "definitely-nonexistent-compiler-argonaut"
        ));
        assert!(!Compiler::has_sanitizers(
            "another-nonexistent-compiler-argonaut"
        ));
    }

    /// Verifies fuzzy matching triggers runner-up ambiguity errors with 2+ close candidates and succeeds for clear winners.
    #[test]
    fn fuzzy_match_disambiguates_when_multiple_candidates_exist() {
        let ambiguous = Compiler::fuzzy_match_candidates(
            "problem_a",
            vec![
                (PathBuf::from("/tmp/problem_1.out"), "problem_1".to_string()),
                (PathBuf::from("/tmp/problem_2.out"), "problem_2".to_string()),
            ],
        );
        let err = ambiguous.expect_err("expected ambiguity error for closely scored candidates");
        assert!(
            err.to_string().contains("Ambiguous target 'problem_a'"),
            "unexpected error: {err}"
        );

        let clear = Compiler::fuzzy_match_candidates(
            "shortest_path",
            vec![
                (
                    PathBuf::from("/tmp/shortest_paths.out"),
                    "shortest_paths".to_string(),
                ),
                (
                    PathBuf::from("/tmp/segment_tree.out"),
                    "segment_tree".to_string(),
                ),
            ],
        )
        .expect("expected clear winner");
        assert_eq!(clear.0, PathBuf::from("/tmp/shortest_paths.out"));
        assert!(clear.1.starts_with("shortest_paths (jaro-winkler"));

        let missing = Compiler::fuzzy_match_candidates(
            "zzzzzzzz",
            vec![(PathBuf::from("/tmp/alpha.out"), "alpha".to_string())],
        );
        assert!(missing.is_err());
    }

    /// Verifies `rank_cross_compiler` scores 64-bit/32-bit Linux/glibc and bare-metal targets accurately.
    #[test]
    fn rank_cross_compiler_prioritizes_riscv64_linux() {
        assert_eq!(
            Compiler::rank_cross_compiler("riscv64-linux-gnu-g++"),
            Some(3)
        );
        assert_eq!(
            Compiler::rank_cross_compiler("riscv64-unknown-linux-glibc-c++"),
            Some(3)
        );
        assert_eq!(
            Compiler::rank_cross_compiler("riscv64-unknown-elf-g++"),
            Some(2)
        );
        assert_eq!(
            Compiler::rank_cross_compiler("riscv32-linux-gnu-g++"),
            Some(1)
        );
        assert_eq!(
            Compiler::rank_cross_compiler("riscv32-unknown-elf-c++"),
            Some(0)
        );
        assert_eq!(Compiler::rank_cross_compiler("riscv64-linux-gnu-gcc"), None);
        assert_eq!(Compiler::rank_cross_compiler("x86_64-linux-gnu-g++"), None);
    }

    /// Verifies cross-compiler selection checks executable permissions, honors ranking, preserves ties, and falls back.
    #[test]
    fn select_cross_compiler_filters_non_executables_and_ranks_candidates() {
        let workspace = TempWorkspace::new("cross_compiler");
        let dir_one = workspace.path.join("bin1");
        let dir_two = workspace.path.join("bin2");
        fs::create_dir_all(&dir_one).expect("create bin1");
        fs::create_dir_all(&dir_two).expect("create bin2");

        create_tool_entry(&dir_one, "riscv64-linux-gnu-g++", false);
        create_tool_entry(&dir_one, "riscv32-linux-gnu-g++", true);
        create_tool_entry(&dir_two, "riscv64-unknown-elf-g++", true);
        fs::create_dir_all(dir_one.join("riscv64-glibc-g++")).expect("create fake dir");

        let dir_three = workspace.path.join("bin3");
        fs::create_dir_all(&dir_three).expect("create bin3");
        create_tool_entry(&dir_three, "riscv64-other-g++", true);

        let selected = Compiler::select_cross_compiler(
            "g++",
            [dir_one.clone(), dir_two.clone(), dir_three.clone()].into_iter(),
        );
        assert_eq!(selected, "riscv64-unknown-elf-g++");

        create_tool_entry(&dir_two, "riscv64-unknown-linux-gnu-g++", true);
        create_tool_entry(&dir_three, "riscv64-linux-musl-g++", true);
        let selected_higher =
            Compiler::select_cross_compiler("g++", [dir_one, dir_two, dir_three].into_iter());
        assert_eq!(selected_higher, "riscv64-unknown-linux-gnu-g++");

        assert_eq!(
            Compiler::select_cross_compiler("clang++", std::iter::empty()),
            "clang++ --target=riscv64"
        );
        assert_eq!(
            Compiler::select_cross_compiler("g++", std::iter::empty()),
            "riscv64-linux-gnu-g++"
        );
    }
}
