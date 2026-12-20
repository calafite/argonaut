// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19

//! automated GDB crash tracing with Python scripting and CLI fallback parsing.

use crate::utils::paths::ProjectLayout;
use crate::utils::process::ProcessUtil;
use crate::utils::ui::Ui;
use anyhow::Result;
use colored::Colorize;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// timeout applied to GDB subprocesses during automated crash tracing.
const GDB_TIMEOUT: Duration = Duration::from_secs(10);

/// single stack frame parsed from structured Python GDB tracer output.
struct PythonFrame {
    /// demangled or raw symbol name for the frame (`??` when missing).
    func: String,
    /// source file path or filename reported by GDB (`??` when missing).
    file: String,
    /// source line number as text (`"0"` when unavailable).
    line_num: String,
    /// trimmed source line snippet for the crashing frame, if readable.
    code: String,
}

/// parsed crash report emitted by `tracer.py`.
struct PythonTrace {
    /// crash description emitted by GDB (`@@ARGO_REASON@@`), if any.
    reason: Option<String>,
    /// collected stack frames up to `bt_limit`.
    frames: Vec<PythonFrame>,
    /// whether any frame lacked function or file debug symbols.
    missing_symbols: bool,
}

/// parsed crash report extracted from plain CLI GDB batch output.
struct FallbackTrace {
    /// raw `#<index>` backtrace lines.
    frames: Vec<String>,
    /// signal or termination summary line from GDB.
    crash_reason: String,
    /// offending source line snippet printed before backtrace frames.
    offending_line: String,
    /// whether any frame contained `?? ()` indicating missing debug info.
    missing_symbols: bool,
}

/// collects and formats GDB crash backtraces when a child binary terminates abnormally.
pub(crate) struct CrashTracer;

impl CrashTracer {
    /// collects and prints a GDB crash trace using either the default `in.txt` or `/dev/null`.
    pub(crate) fn print_trace(binary: &Path, use_file: bool, bt_limit: usize) {
        if use_file {
            let input_path = ProjectLayout::from_binary(binary).default_input();
            Self::trace_input(binary, Some(&input_path), bt_limit);
        } else {
            Self::trace_input(binary, None, bt_limit);
        }
    }

    /// collects and prints a GDB crash trace redirecting stdin from `input_path` or `/dev/null`.
    pub(crate) fn trace_input(binary: &Path, input_path: Option<&Path>, bt_limit: usize) {
        let input_redirect = match input_path {
            Some(path) => path.to_string_lossy().into_owned(),
            None => "/dev/null".to_string(),
        };

        let tracer_path = match Self::write_tracer(binary) {
            Ok(path) => path,
            Err(_) => {
                Ui::warn("Could not write Python tracer. Falling back to CLI parsing...");
                Self::trace_fallback(binary, &input_redirect, bt_limit);
                return;
            }
        };

        let mut gdb = Command::new("gdb");
        gdb.env("ARGO_INPUT_REDIRECT", &input_redirect)
            .env("ARGO_BT_LIMIT", bt_limit.to_string())
            .env("LC_ALL", "C")
            .args([
                "-q",
                "-batch",
                "-x",
                tracer_path.to_str().unwrap_or(""),
                binary.to_str().unwrap_or(""),
            ]);

        let output = match ProcessUtil::run_timeout(&mut gdb, GDB_TIMEOUT) {
            Ok(output) => output,
            Err(err) if err.kind() == io::ErrorKind::TimedOut => {
                Ui::warn("GDB timed out while collecting crash trace.");
                return;
            }
            Err(_) => {
                Ui::warn("Could not execute 'gdb'; ensure GDB is installed in your PATH.");
                return;
            }
        };

        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );

        let unsupported = combined.contains("Python scripting is not supported");
        if unsupported || !combined.contains("@@ARGO_") {
            Self::trace_fallback(binary, &input_redirect, bt_limit);
            return;
        }

        let trace = Self::parse_python(&combined);
        Self::render_python(trace);
    }

    /// writes the embedded `tracer.py` script into `.argo/` and returns its path.
    fn write_tracer(binary: &Path) -> Result<PathBuf> {
        let layout = ProjectLayout::from_binary(binary);
        let cache_dir = layout.cache_dir();
        fs::create_dir_all(&cache_dir)?;

        let tracer_path = layout.tracer_script();
        fs::write(&tracer_path, include_str!("../tracer.py"))?;
        Ok(tracer_path)
    }

    /// runs plain GDB CLI backtrace commands when Python GDB scripting is unavailable.
    fn trace_fallback(binary: &Path, input_redirect: &str, bt_limit: usize) {
        let quoted_input = ProcessUtil::shell_quote(input_redirect);
        let run_redirect = format!("run < {quoted_input} > /dev/null 2>&1");
        let limit_command = format!("set backtrace limit {bt_limit}");

        let mut gdb = Command::new("gdb");
        gdb.env("LC_ALL", "C");
        gdb.args([
            "-q",
            "-batch",
            "-ex",
            "set print address off",
            "-ex",
            &limit_command,
            "-ex",
            &run_redirect,
            "-ex",
            "bt",
            binary.to_str().unwrap_or_default(),
        ]);

        match ProcessUtil::run_timeout(&mut gdb, GDB_TIMEOUT) {
            Ok(output) => {
                let combined = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                let trace = Self::parse_fallback(&combined);
                Self::render_fallback(trace);
            }
            Err(err) if err.kind() == io::ErrorKind::TimedOut => {
                Ui::warn("GDB timed out while collecting fallback crash trace.");
            }
            Err(_) => {}
        }
    }

    /// parses structured error and frame records from Python GDB output.
    fn parse_python(output: &str) -> PythonTrace {
        let mut reason = None;
        let mut frames = Vec::new();
        let mut missing_symbols = false;

        for line in output.lines() {
            if line.strip_prefix("@@ARGO_ERR@@").is_some() {
                reason = Some("GDB Python tracer reported an error.".to_string());
                continue;
            }

            if line.strip_prefix("@@ARGO_REASON@@").is_some() {
                reason = Some("GDB reported a crash while collecting the trace.".to_string());
                continue;
            }

            if let Some(frame_data) = line.strip_prefix("@@ARGO_FRAME@@") {
                let parts: Vec<&str> = frame_data.splitn(4, "@@").collect();
                if parts.len() == 4 {
                    let func = parts[0].to_string();
                    let file = parts[1].to_string();
                    let line_num = parts[2].to_string();
                    let code = parts[3].to_string();

                    if func == "??" || file == "??" {
                        missing_symbols = true;
                    }

                    frames.push(PythonFrame {
                        func,
                        file,
                        line_num,
                        code,
                    });
                }
            }
        }

        PythonTrace {
            reason,
            frames,
            missing_symbols,
        }
    }

    /// renders a formatted `PythonTrace` report to stdout.
    fn render_python(trace: PythonTrace) {
        Ui::section("Automated Crash Trace");

        if let Some(reason) = trace.reason.clone() {
            println!("  {} {}", "💥".red(), reason.red().bold());
        }

        for frame in trace.frames {
            let display_file = if frame.file.starts_with('/') {
                Path::new(&frame.file)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            } else {
                frame.file.clone()
            };

            if frame.file != "??" && frame.line_num != "0" {
                println!(
                    "  {} {} at {}:{}",
                    "↳".dimmed(),
                    frame.func.cyan().bold(),
                    display_file.yellow(),
                    frame.line_num.yellow().bold()
                );
                if !frame.code.is_empty() {
                    println!("      {} {}", ">".red(), frame.code.white());
                }
            } else {
                println!("  {} {}", "↳".dimmed(), frame.func.cyan().bold());
            }
        }

        if trace.missing_symbols {
            println!();
            Ui::info(
                "Trace missing symbols ('??'). Rebuild via `argo debug` for exact line numbers.",
            );
        } else if trace.reason.is_none() {
            Ui::warn("GDB failed to isolate the crash. Run manually for details.");
        }
    }

    /// extracts crash reason, source line, and stack frames from plain GDB batch output.
    fn parse_fallback(output: &str) -> FallbackTrace {
        let mut frames = Vec::new();
        let mut crash_reason = String::new();
        let mut offending_line = String::new();
        let mut missing_symbols = false;

        for line in output.lines() {
            let trimmed = line.trim();
            if trimmed.contains("?? ()") {
                missing_symbols = true;
            }

            let is_frame = trimmed.starts_with('#')
                && trimmed[1..]
                    .chars()
                    .next()
                    .is_some_and(|character| character.is_ascii_digit());
            if is_frame {
                frames.push(trimmed.to_string());
                continue;
            }

            if trimmed.starts_with("Program received signal")
                || trimmed.starts_with("Program terminated")
            {
                crash_reason = trimmed.to_string();
                continue;
            }

            if !frames.is_empty() {
                continue;
            }

            if let Some((line_number, _)) =
                trimmed.split_once(|character: char| character.is_whitespace())
            {
                let is_digits = !line_number.is_empty()
                    && line_number
                        .chars()
                        .all(|character| character.is_ascii_digit());
                if is_digits {
                    offending_line = trimmed.to_string();
                }
            }
        }

        FallbackTrace {
            frames,
            crash_reason,
            offending_line,
            missing_symbols,
        }
    }

    /// renders a formatted `FallbackTrace` report to stdout.
    fn render_fallback(trace: FallbackTrace) {
        Ui::section("Instant GDB Stack Trace (Fallback Mode)");

        if !trace.crash_reason.is_empty() {
            println!("  {}", trace.crash_reason.red().bold());
        }
        if !trace.offending_line.is_empty() {
            println!("  {}", trace.offending_line.yellow().bold());
        }
        for frame in trace.frames {
            println!("  {}", frame.cyan().bold());
        }

        if trace.missing_symbols {
            println!();
            Ui::info(
                "Trace missing symbols ('??'). Rebuild via `argo debug` for exact line numbers.",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::CrashTracer;

    /// verifies the error marker produces a safe diagnostic and leaves decoded frames intact.
    #[test]
    fn marker_frames() {
        let trace = CrashTracer::parse_python(
            "@@ARGO_ERR@@untrusted payload with a fake path\n@@ARGO_FRAME@@main@@main.cpp@@9@@return 1;",
        );

        assert!(include_str!("../tracer.py").contains("@@ARGO_ERR@@"));
        assert_eq!(
            trace.reason.as_deref(),
            Some("GDB Python tracer reported an error.")
        );
        assert_eq!(trace.frames.len(), 1);
        assert_eq!(trace.frames[0].func, "main");
        assert_eq!(trace.frames[0].file, "main.cpp");
        assert_eq!(trace.frames[0].line_num, "9");
    }
}
