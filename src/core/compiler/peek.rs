// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19

//! assembly emission, metadata cleaning, symbol demangling, and mode diffing.

mod diff;

use super::{BuildArguments, Compiler};
use crate::config::settings::Configuration;
use crate::utils::paths::PathUtilities;
use crate::utils::temp::TempDir;
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use colored::Colorize;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// options for assembly generation, filtering, demangling, and mode comparison.
#[derive(Debug, Clone, Default)]
pub struct PeekOptions<'a> {
    /// optional custom destination path for emitted assembly (defaults to `<stem>.s`).
    pub out: Option<&'a Path>,
    /// keep debug flags and sanitizer instrumentation when compiling to assembly.
    pub debug: bool,
    /// cross-compile to RISC-V 64 for compact, readable assembly output.
    pub reduced: bool,
    /// strip assembler metadata directives and collapse excess blank lines.
    pub clean: bool,
    /// demangle C++ symbol names using `c++filt`.
    pub demangle: bool,
    /// optional secondary optimization mode to diff against the primary mode.
    pub compare: Option<&'a str>,
    /// additional `-I` include directories supplied by the caller.
    pub include_dirs: &'a [String],
    /// optional C++ standard version override (e.g., `17`, `20`, `23`).
    pub std: Option<u32>,
    /// optional optimization profile override (`default`, `o3`, or `ofast`).
    pub mode: Option<&'a str>,
}

impl Compiler {
    /// emits assembly for `file` using either the configured compiler or a RISC-V cross-compiler.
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

    /// emits assembly for `file` or diffs two optimization modes according to `options`.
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

    /// generates assembly output for `args.file` to `out_path` or `<stem>.s`.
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

    /// constructs `BuildArguments` configured for emitting assembly for a peek invocation.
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

    /// compiles both the primary mode and `other_mode` to temporary `.s` files, applies cleanup/demangling, and prints the unified diff.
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

    /// applies optional metadata cleaning and C++ symbol demangling to emitted assembly text.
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

    /// prints unified diff text with colorized `-`, `+`, `@@`, and header lines.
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

    /// strips noisy assembler metadata directives and collapses consecutive blank lines to at most two newlines.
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

    /// returns `true` when `trimmed` is a noisy compiler metadata directive that should be stripped.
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

    /// checks whether `line` begins with `directive` followed by whitespace or end-of-line.
    fn has_directive(line: &str, directive: &str) -> bool {
        match line.strip_prefix(directive) {
            Some(rest) => rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t'),
            None => false,
        }
    }

    /// demangles C++ symbols in `asm_text` via `c++filt`, warning and returning `asm_text` unchanged on failure.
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

    /// computes a unified diff with the system utility and falls back to the internal lcs algorithm.
    /// equal inputs produce no output; temporary-file and process failures use the fallback.
    ///
    /// # parameters
    /// - `left`: assembly text used as the original side of the comparison.
    /// - `right`: assembly text used as the changed side of the comparison.
    /// - `left_label`: display label for the original assembly.
    /// - `right_label`: display label for the changed assembly.
    ///
    /// # returns
    /// unified diff text, or an empty string when both inputs match.
    pub fn diff_asm(left: &str, right: &str, left_label: &str, right_label: &str) -> String {
        diff::AssemblyDiff::diff_asm(left, right, left_label, right_label)
    }

    /// computes a unified diff in Rust using longest common subsequence line alignment.
    /// equal inputs produce no output, and hunk formatting includes three context lines.
    ///
    /// # parameters
    /// - `left`: assembly text used as the original side of the comparison.
    /// - `right`: assembly text used as the changed side of the comparison.
    /// - `left_label`: display label for the original assembly.
    /// - `right_label`: display label for the changed assembly.
    ///
    /// # returns
    /// unified diff text, or an empty string when both inputs match.
    pub fn diff_fallback(left: &str, right: &str, left_label: &str, right_label: &str) -> String {
        diff::AssemblyDiff::diff_fallback(left, right, left_label, right_label)
    }
}
