// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19

//! compiler process execution, diagnostic capture, and result reporting.

use super::{BuildArguments, Compiler};
use crate::utils::paths::ProjectLayout;
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use colored::Colorize;
use std::fs;
use std::path::Path;
use std::process::Command;

/// parsed compiler error and warning counts with the first error message.
struct CompilerDiag {
    /// number of error or fatal-error lines.
    errors: usize,
    /// number of warning lines.
    warnings: usize,
    /// first trimmed error line, when present.
    first: Option<String>,
}

/// owns compiler process execution and user-facing result reporting.
pub(super) struct CompilerIo;

impl CompilerIo {
    /// chooses logged or inherited-stdio execution from the build options.
    /// logged execution persists combined output and reports diagnostic counts.
    ///
    /// # parameters
    /// - `command`: configured compiler process.
    /// - `arguments`: build settings controlling logging and compiler identity.
    ///
    /// # returns
    /// success when the compiler exits successfully, or a contextual error on failure.
    pub(super) fn run_build(command: &mut Command, arguments: &BuildArguments) -> Result<()> {
        if arguments.log_file {
            let layout = ProjectLayout::from_source(&arguments.file);
            let target = arguments
                .file
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy();
            let error_file = layout.error_log(&target);
            Self::logged_exec(command, &arguments.compiler_cmd, &error_file)
        } else {
            Self::standard_exec(command, &arguments.compiler_cmd)
        }
    }

    /// runs a compiler while saving combined output and summarizing diagnostic lines.
    /// a nonzero exit returns an error with counts and the first error; log write failures propagate.
    ///
    /// # parameters
    /// - `command`: configured compiler process.
    /// - `compiler_cmd`: command text used to identify the executable in spawn errors.
    /// - `error_file`: destination for combined standard output and error.
    ///
    /// # returns
    /// success on a zero exit status, including a warning summary when warnings exist.
    fn logged_exec(command: &mut Command, compiler_cmd: &str, error_file: &Path) -> Result<()> {
        let output = match command.output() {
            Ok(output) => output,
            Err(_) => {
                let binary = Compiler::compiler_bin(compiler_cmd)?;
                anyhow::bail!("Failed to invoke '{binary}'. Is it installed?");
            }
        };

        let mut combined = Vec::new();
        combined.extend_from_slice(&output.stdout);
        combined.extend_from_slice(&output.stderr);
        fs::write(error_file, combined).context("Failed to write error log file")?;

        let stderr_text = String::from_utf8_lossy(&output.stderr);
        let diagnostics = Self::parse_diag(&stderr_text);

        if !output.status.success() {
            let mut error_message = format!(
                "compilation failed: {} errors, {} warnings",
                diagnostics.errors, diagnostics.warnings
            );

            if let Some(first_message) = diagnostics.first {
                let colored_message = first_message.trim().red();
                let dimmed_arrow = "↳".dimmed();
                error_message.push_str(&format!("\n {} {}", dimmed_arrow, colored_message));
            }

            let full_log = format!("full log saved to {}", error_file.display()).dimmed();
            error_message.push_str(&format!("\n {} {}", "".cyan(), full_log));

            Err(anyhow::anyhow!(error_message))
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

    /// runs the compiler with inherited standard streams and reports successful completion.
    /// spawn and nonzero-status failures are returned without suppressing diagnostics.
    ///
    /// # parameters
    /// - `command`: configured compiler process.
    /// - `compiler_cmd`: command text used to identify the executable in spawn errors.
    ///
    /// # returns
    /// success for a zero exit status, otherwise a contextual compilation error.
    fn standard_exec(command: &mut Command, compiler_cmd: &str) -> Result<()> {
        Self::exec_cmd(command, compiler_cmd)?;
        Ui::ok("compiled successfully");
        Ok(())
    }

    /// counts compiler error and warning lines and retains the first error message.
    /// each stderr line contributes at most one category.
    ///
    /// # parameters
    /// - `stderr`: compiler diagnostic text.
    ///
    /// # returns
    /// error and warning counts with the first error line, if any.
    fn parse_diag(stderr: &str) -> CompilerDiag {
        let mut errors: usize = 0;
        let mut warnings: usize = 0;
        let mut first = None;

        for line in stderr.lines() {
            let lowered = line.to_lowercase();
            if lowered.contains("error:") || lowered.contains("fatal error:") {
                errors += 1;
                if first.is_none() {
                    first = Some(line.trim().to_string());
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

    /// executes a compiler command and converts spawn or nonzero-exit failures into errors.
    /// the process status is checked before reporting success.
    ///
    /// # parameters
    /// - `command`: configured compiler process.
    /// - `compiler_cmd`: command text used to identify the executable in spawn errors.
    ///
    /// # returns
    /// success for a zero exit status, otherwise a contextual error.
    fn exec_cmd(command: &mut Command, compiler_cmd: &str) -> Result<()> {
        let status = command.status().map_err(|_| {
            let binary = Compiler::compiler_bin(compiler_cmd).unwrap_or_default();
            anyhow::anyhow!("Failed to invoke '{binary}'. Is it installed?")
        })?;

        if !status.success() {
            anyhow::bail!("compilation failed ({status})");
        }

        Ok(())
    }
}
