//! Assembly emission, metadata cleaning, symbol demangling, and mode diffing.

use super::{BuildArguments, Compiler};
use crate::config::settings::Configuration;
use crate::utils::paths::PathUtilities;
use crate::utils::temp::{TempDir, TempFile};
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use colored::Colorize;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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

/// Line-level edit operation produced by the pure-Rust LCS diff engine.
enum DiffOp<'a> {
    /// Line present identically in both inputs.
    Equal(&'a str),
    /// Line removed from the left input.
    Delete(&'a str),
    /// Line added in the right input.
    Insert(&'a str),
}

impl Compiler {
    /// Emits assembly for `file` using either the configured compiler or a RISC-V cross-compiler.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_peek(
        file: &Path,
        out_path: Option<&Path>,
        debug: bool,
        reduced: bool,
        cli_includes: &[String],
        std_override: Option<u32>,
        mode_override: Option<&str>,
        config: &Configuration,
    ) -> Result<()> {
        let options = PeekOptions {
            out: out_path,
            debug,
            reduced,
            clean: false,
            demangle: false,
            compare: None,
            include_dirs: cli_includes,
            std: std_override,
            mode: mode_override,
        };
        Self::peek_with(file, options, config)
    }

    /// Emits assembly for `file` or diffs two optimization modes according to `options`.
    pub fn peek_with(file: &Path, options: PeekOptions<'_>, config: &Configuration) -> Result<()> {
        if Self::is_assembly(file) {
            anyhow::bail!("Cannot peek assembly output of a pure assembly file.");
        }

        let std_ver = options.std.unwrap_or(config.build.std);
        let dirs = PathUtilities::include_dirs(options.include_dirs, config, file);

        Ui::section("Assembly Peek");
        Ui::meta("source", file.display());

        let compiler = if options.reduced {
            Self::cross_compiler(&config.build.compiler)
        } else {
            config.build.compiler.clone()
        };

        Ui::meta("compiler", &compiler);
        Ui::meta("std", format!("C++{}", std_ver));

        if let Some(other_mode) = options.compare {
            return Self::compare_modes(
                file,
                &compiler,
                std_ver,
                &dirs,
                &options,
                other_mode,
                config.build.log_file,
            );
        }

        let mode = options.mode.unwrap_or_default().to_lowercase();
        let args = Self::peek_args(
            file,
            options.debug,
            &dirs,
            &compiler,
            std_ver,
            config.build.log_file,
            &mode,
        );

        let output_path = Self::peek(args, options.out)?;
        if options.clean || options.demangle {
            let read_err = || {
                format!(
                    "Failed to read emitted assembly file {}",
                    output_path.display()
                )
            };
            let raw = fs::read_to_string(&output_path).with_context(read_err)?;
            let processed = Self::process_asm(&raw, options.clean, options.demangle);
            let write_err = || {
                format!(
                    "Failed to write processed assembly file {}",
                    output_path.display()
                )
            };
            fs::write(&output_path, processed).with_context(write_err)?;
        }

        Ok(())
    }

    /// Generates assembly output for `args.file` to `out_path` or `<stem>.s`.
    pub fn peek(args: BuildArguments, out_path: Option<&Path>) -> Result<PathBuf> {
        Self::validate_file(&args.file)?;
        let _cache_dir = Self::setup_cache(&args.file)?;

        if Self::is_assembly(&args.file) {
            anyhow::bail!("Cannot peek assembly output of a pure assembly file.");
        }

        let output_file = match out_path {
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

        Self::run_build(&mut command, &args)?;

        Ui::ok(format!(
            "assembly output written to {}",
            output_file.display()
        ));
        Ok(output_file)
    }

    /// Constructs `BuildArguments` configured for emitting assembly for a peek invocation.
    fn peek_args(
        file: &Path,
        debug: bool,
        dirs: &[PathBuf],
        compiler: &str,
        std_ver: u32,
        log_file: bool,
        mode: &str,
    ) -> BuildArguments {
        BuildArguments::new()
            .file(file)
            .debug(debug)
            .includes(dirs)
            .cmd(compiler)
            .std(std_ver)
            .log(log_file)
            .mode(mode)
    }

    /// Compiles both the primary mode and `other_mode` to temporary `.s` files, applies cleanup/demangling, and prints the unified diff.
    #[allow(clippy::too_many_arguments)]
    fn compare_modes(
        file: &Path,
        compiler: &str,
        std_ver: u32,
        dirs: &[PathBuf],
        options: &PeekOptions<'_>,
        other_mode: &str,
        log_file: bool,
    ) -> Result<()> {
        let base_label = match options.mode {
            Some(mode) if !mode.is_empty() => mode,
            _ => "default",
        };
        Ui::meta("compare", format!("{base_label} vs {other_mode}"));

        let temp_dir = TempDir::create("peek_compare")?;
        let left_path = temp_dir.path().join("left.s");
        let right_path = temp_dir.path().join("right.s");

        let left_args = Self::peek_args(
            file,
            options.debug,
            dirs,
            compiler,
            std_ver,
            log_file,
            &base_label.to_lowercase(),
        );
        let right_args = Self::peek_args(
            file,
            options.debug,
            dirs,
            compiler,
            std_ver,
            log_file,
            &other_mode.to_lowercase(),
        );

        Self::peek(left_args, Some(&left_path))?;
        Self::peek(right_args, Some(&right_path))?;

        let left_err = || {
            format!(
                "Failed to read temporary assembly file {}",
                left_path.display()
            )
        };
        let left_raw = fs::read_to_string(&left_path).with_context(left_err)?;
        let right_err = || {
            format!(
                "Failed to read temporary assembly file {}",
                right_path.display()
            )
        };
        let right_raw = fs::read_to_string(&right_path).with_context(right_err)?;

        let left_asm = Self::process_asm(&left_raw, options.clean, options.demangle);
        let right_asm = Self::process_asm(&right_raw, options.clean, options.demangle);
        let diff_text = Self::diff_asm(&left_asm, &right_asm, base_label, other_mode);

        if diff_text.is_empty() {
            Ui::ok("assembly outputs are identical");
        } else {
            println!();
            Self::print_diff(&diff_text);
        }

        Ok(())
    }

    /// Applies optional metadata cleaning and C++ symbol demangling to emitted assembly text.
    fn process_asm(asm_text: &str, clean: bool, demangle: bool) -> String {
        let cleaned = if clean {
            Self::clean_asm(asm_text)
        } else {
            asm_text.to_string()
        };
        if demangle {
            Self::demangle_asm(&cleaned)
        } else {
            cleaned
        }
    }

    /// Prints unified diff text with colorized `-`, `+`, `@@`, and header lines.
    fn print_diff(diff_text: &str) {
        for line in diff_text.lines() {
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
    pub fn clean_asm(asm_text: &str) -> String {
        let mut kept: Vec<&str> = Vec::new();
        let mut blank_run: usize = 0;

        for line in asm_text.lines() {
            let trimmed = line.trim_start();
            if Self::noisy_line(trimmed) {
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
        if asm_text.ends_with('\n') {
            cleaned.push('\n');
        }
        cleaned
    }

    /// Returns `true` when `trimmed` is a noisy compiler metadata directive that should be stripped.
    fn noisy_line(trimmed: &str) -> bool {
        trimmed.starts_with(".cfi_")
            || Self::has_directive(trimmed, ".file")
            || Self::has_directive(trimmed, ".loc")
            || Self::has_directive(trimmed, ".ident")
            || Self::has_directive(trimmed, ".addrsig")
            || Self::has_directive(trimmed, ".addrsig_sym")
            || Self::has_directive(trimmed, ".size")
            || Self::has_directive(trimmed, ".type")
            || trimmed.starts_with(".section .note.")
            || trimmed.starts_with(".section\t.note.")
    }

    /// Checks whether `line` begins with `directive` followed by whitespace or end-of-line.
    fn has_directive(line: &str, directive: &str) -> bool {
        match line.strip_prefix(directive) {
            Some(rest) => rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t'),
            None => false,
        }
    }

    /// Demangles C++ symbols in `asm_text` via `c++filt`, warning and returning `asm_text` unchanged on failure.
    pub fn demangle_asm(asm_text: &str) -> String {
        if asm_text.is_empty() {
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
                return asm_text.to_string();
            }
        };

        let stdin = child.stdin.take();
        let (wait_result, write_err) = std::thread::scope(|scope| {
            let writer = scope.spawn(move || match stdin {
                Some(mut pipe) => pipe.write_all(asm_text.as_bytes()).is_err(),
                None => false,
            });
            let wait_result = child.wait_with_output();
            let write_err = writer.join().unwrap_or(true);
            (wait_result, write_err)
        });

        let output = match wait_result {
            Ok(output) if !write_err && output.status.success() => output,
            _ => {
                Ui::warn("c++filt failed; keeping mangled symbols");
                return asm_text.to_string();
            }
        };

        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Computes a unified diff between `left` and `right` using system `diff -u` or pure-Rust LCS fallback.
    pub fn diff_asm(left: &str, right: &str, left_label: &str, right_label: &str) -> String {
        if left == right {
            return String::new();
        }

        let left_file = match TempFile::create("peek_left", "s", left.as_bytes()) {
            Ok(file) => file,
            Err(_) => return Self::diff_fallback(left, right, left_label, right_label),
        };
        let right_file = match TempFile::create("peek_right", "s", right.as_bytes()) {
            Ok(file) => file,
            Err(_) => return Self::diff_fallback(left, right, left_label, right_label),
        };

        let output = Command::new("diff")
            .args(["-u", "--label", left_label, "--label", right_label])
            .arg(left_file.path())
            .arg(right_file.path())
            .output();

        match output {
            Ok(result) if matches!(result.status.code(), Some(0) | Some(1)) => {
                String::from_utf8_lossy(&result.stdout).into_owned()
            }
            _ => Self::diff_fallback(left, right, left_label, right_label),
        }
    }

    /// Computes a unified diff in pure Rust using longest common subsequence line alignment.
    pub fn diff_fallback(left: &str, right: &str, left_label: &str, right_label: &str) -> String {
        if left == right {
            return String::new();
        }

        let left_lines: Vec<&str> = left.lines().collect();
        let right_lines: Vec<&str> = right.lines().collect();
        let ops = Self::diff_ops(&left_lines, &right_lines);
        Self::format_hunks(&ops, left_label, right_label)
    }

    /// Builds a line-level edit script between `left_lines` and `right_lines` via prefix/suffix trimming and LCS DP.
    fn diff_ops<'a>(left_lines: &[&'a str], right_lines: &[&'a str]) -> Vec<DiffOp<'a>> {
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
        let left_len = mid_left.len();
        let right_len = mid_right.len();
        let cols = right_len + 1;
        let mut table = vec![0u32; (left_len + 1) * cols];

        for row in (0..left_len).rev() {
            for col in (0..right_len).rev() {
                if mid_left[row] == mid_right[col] {
                    table[row * cols + col] = table[(row + 1) * cols + (col + 1)] + 1;
                } else {
                    let down = table[(row + 1) * cols + col];
                    let across = table[row * cols + (col + 1)];
                    table[row * cols + col] = down.max(across);
                }
            }
        }

        let mut ops = Vec::with_capacity(left_lines.len() + right_lines.len());
        for line in &left_lines[..prefix_len] {
            ops.push(DiffOp::Equal(line));
        }

        let mut left_idx = 0;
        let mut right_idx = 0;
        while left_idx < left_len && right_idx < right_len {
            if mid_left[left_idx] == mid_right[right_idx] {
                ops.push(DiffOp::Equal(mid_left[left_idx]));
                left_idx += 1;
                right_idx += 1;
            } else if table[(left_idx + 1) * cols + right_idx]
                >= table[left_idx * cols + (right_idx + 1)]
            {
                ops.push(DiffOp::Delete(mid_left[left_idx]));
                left_idx += 1;
            } else {
                ops.push(DiffOp::Insert(mid_right[right_idx]));
                right_idx += 1;
            }
        }
        while left_idx < left_len {
            ops.push(DiffOp::Delete(mid_left[left_idx]));
            left_idx += 1;
        }
        while right_idx < right_len {
            ops.push(DiffOp::Insert(mid_right[right_idx]));
            right_idx += 1;
        }

        for line in &left_lines[left_lines.len() - suffix_len..] {
            ops.push(DiffOp::Equal(line));
        }

        ops
    }

    /// Groups `ops` into unified diff hunks with 3 lines of context and formats `---`/`+++`/`@@` headers.
    fn format_hunks(ops: &[DiffOp<'_>], left_label: &str, right_label: &str) -> String {
        const CONTEXT: usize = 3;

        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for (idx, op) in ops.iter().enumerate() {
            if matches!(op, DiffOp::Equal(_)) {
                continue;
            }
            let window_start = idx.saturating_sub(CONTEXT);
            let window_end = (idx + CONTEXT + 1).min(ops.len());
            match ranges.last_mut() {
                Some(last) if last.1 >= window_start => {
                    last.1 = window_end;
                    continue;
                }
                _ => {}
            }
            ranges.push((window_start, window_end));
        }

        if ranges.is_empty() {
            return String::new();
        }

        let mut left_at = Vec::with_capacity(ops.len() + 1);
        let mut right_at = Vec::with_capacity(ops.len() + 1);
        let mut left_pos = 0usize;
        let mut right_pos = 0usize;
        left_at.push(left_pos);
        right_at.push(right_pos);
        for op in ops {
            match op {
                DiffOp::Equal(_) => {
                    left_pos += 1;
                    right_pos += 1;
                }
                DiffOp::Delete(_) => {
                    left_pos += 1;
                }
                DiffOp::Insert(_) => {
                    right_pos += 1;
                }
            }
            left_at.push(left_pos);
            right_at.push(right_pos);
        }

        let mut output = String::new();
        output.push_str(&format!("--- {left_label}\n+++ {right_label}\n"));

        for (hunk_start, hunk_end) in ranges {
            let left_count = left_at[hunk_end] - left_at[hunk_start];
            let right_count = right_at[hunk_end] - right_at[hunk_start];
            let left_start = if left_count == 0 {
                left_at[hunk_start]
            } else {
                left_at[hunk_start] + 1
            };
            let right_start = if right_count == 0 {
                right_at[hunk_start]
            } else {
                right_at[hunk_start] + 1
            };
            output.push_str(&format!(
                "@@ -{left_start},{left_count} +{right_start},{right_count} @@\n"
            ));

            for op in &ops[hunk_start..hunk_end] {
                match op {
                    DiffOp::Equal(line) => {
                        output.push(' ');
                        output.push_str(line);
                        output.push('\n');
                    }
                    DiffOp::Delete(line) => {
                        output.push('-');
                        output.push_str(line);
                        output.push('\n');
                    }
                    DiffOp::Insert(line) => {
                        output.push('+');
                        output.push_str(line);
                        output.push('\n');
                    }
                }
            }
        }

        output
    }
}
