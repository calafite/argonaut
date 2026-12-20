// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19
use crate::core::compiler::Compiler;
use crate::utils::process::ProcessUtil;
use crate::utils::ui::Ui;
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// maximum duration to wait for a `--version` or `-v` probe before terminating the child process.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// clipboard utility names probed during environment diagnostics.
const CLIPBOARD_TOOLS: [&str; 4] = ["wl-copy", "xclip", "xsel", "pbcopy"];

/// availability state of an external toolchain executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolStatus {
    /// executable was located at `path` with an optional reported version line.
    Available {
        /// resolved filesystem path to the executable.
        path: PathBuf,
        /// first non-empty version string returned by the executable, if any.
        version: Option<String>,
    },
    /// executable could not be resolved on `PATH` or was not runnable.
    Missing,
}

/// diagnostic check entry describing a probed toolchain binary and its availability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCheck {
    /// command name or invocation string probed for the tool.
    pub name: String,
    /// human-readable description of the role the tool plays in Argonaut.
    pub role: String,
    /// whether Argonaut core workflows depend on this tool being present.
    pub required: bool,
    /// resolved availability and version status for this tool.
    pub status: ToolStatus,
}

/// environment diagnostics service for probing compilers, profilers, debuggers, and system limits.
pub struct Doctor;

impl Doctor {
    /// resolves `name` on `PATH` and captures its version banner when available.
    pub fn check_tool(name: &str) -> ToolStatus {
        let token = match name.split_whitespace().next() {
            Some(token) => token,
            None => return ToolStatus::Missing,
        };

        let path = match ProcessUtil::find_binary(token) {
            Some(path) => path,
            None => return ToolStatus::Missing,
        };

        let version = Self::probe_version(&path, token);
        ToolStatus::Available { path, version }
    }

    /// reads `/proc/sys/kernel/perf_event_paranoid` on Linux and returns `(level, allowed)`.
    pub fn perf_status() -> Option<(i32, bool)> {
        #[cfg(target_os = "linux")]
        {
            let raw_contents =
                std::fs::read_to_string("/proc/sys/kernel/perf_event_paranoid").ok()?;
            let level = raw_contents.trim().parse::<i32>().ok()?;
            Some((level, level <= 1))
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    }

    /// probes the standard Argonaut C++, debugging, profiling, assembly, and clipboard toolchain.
    pub fn collect_report() -> Vec<ToolCheck> {
        let cross_compiler = Compiler::cross_compiler("g++");
        let tool_specs: [(&str, &str, bool); 14] = [
            ("g++", "Primary C++ compiler", true),
            ("clang++", "Alternative C++ compiler", false),
            ("clang-format", "C++ code formatter", false),
            ("gdb", "Crash backtrace debugger", false),
            ("perf", "Linux PMU hardware profiler", false),
            ("valgrind", "Cachegrind memory and cache simulator", false),
            ("llvm-mca", "Static pipeline throughput analyzer", false),
            ("size", "Binary section size inspector", false),
            ("c++filt", "C++ symbol demangler", false),
            (
                cross_compiler.as_str(),
                "RISC-V cross-compiler for reduced assembly",
                false,
            ),
            ("wl-copy", "Wayland clipboard utility", false),
            ("xclip", "X11 clipboard utility", false),
            ("xsel", "X11 clipboard utility", false),
            ("pbcopy", "macOS clipboard utility", false),
        ];

        tool_specs
            .into_iter()
            .map(|(name, role, required)| ToolCheck {
                name: name.to_string(),
                role: role.to_string(),
                required,
                status: Self::check_tool(name),
            })
            .collect()
    }

    /// runs full environment diagnostics and renders tool, kernel, and clipboard status.
    pub fn execute_doctor() -> Result<()> {
        Ui::section("Environment Diagnostics");

        let report = Self::collect_report();
        for check in &report {
            Self::render_check(check);
        }

        println!();
        Self::render_perf();
        Self::render_clip(&report);

        Ok(())
    }

    /// prints a single tool diagnostic line using `Ui::ok`, `Ui::fail`, or `Ui::warn`.
    fn render_check(check: &ToolCheck) {
        match &check.status {
            ToolStatus::Available { path, version } => {
                let detail = match version {
                    Some(version) => format!("{} ({}, {})", check.role, path.display(), version),
                    None => format!("{} ({})", check.role, path.display()),
                };
                Ui::ok(format!("{:<24} {}", check.name, detail));
            }
            ToolStatus::Missing => {
                let message = format!("{:<24} {} (not found)", check.name, check.role);
                if check.required {
                    Ui::fail(message);
                } else {
                    Ui::warn(message);
                }
            }
        }
    }

    /// prints the Linux `perf_event_paranoid` status and remediation command when restricted.
    fn render_perf() {
        match Self::perf_status() {
            Some((level, true)) => {
                Ui::ok(format!(
                    "perf_event_paranoid = {} (hardware PMU profiling enabled)",
                    level
                ));
            }
            Some((level, false)) => {
                Ui::warn(format!(
                    "perf_event_paranoid = {} (restricted; run `sudo sysctl kernel.perf_event_paranoid=-1`)",
                    level
                ));
            }
            None => {}
        }
    }

    /// prints a summary indicating whether any supported system clipboard utility is installed.
    fn render_clip(report: &[ToolCheck]) {
        let available: Vec<&str> = report
            .iter()
            .filter(|check| CLIPBOARD_TOOLS.contains(&check.name.as_str()))
            .filter_map(|check| match check.status {
                ToolStatus::Available { .. } => Some(check.name.as_str()),
                ToolStatus::Missing => None,
            })
            .collect();

        if available.is_empty() {
            Ui::warn("Clipboard: no utility found (install wl-copy, xclip, xsel, or pbcopy)");
        } else {
            Ui::ok(format!("Clipboard: ready via {}", available.join(", ")));
        }
    }

    /// queries `--version` for `path`, falling back to `-v` for `size`.
    fn probe_version(path: &Path, token: &str) -> Option<String> {
        if let Some(version) = Self::run_probe(path, "--version") {
            return Some(version);
        }

        let basename = Path::new(token)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(token);
        if basename == "size" {
            return Self::run_probe(path, "-V");
        }

        None
    }

    /// runs `path` with `flag` under a short timeout guard and extracts the first non-empty line.
    fn run_probe(path: &Path, flag: &str) -> Option<String> {
        let mut command = Command::new(path);
        command.arg(flag).stdin(Stdio::null());
        let output = ProcessUtil::run_timeout(&mut command, PROBE_TIMEOUT).ok()?;
        if !output.status.success() {
            return None;
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        if let Some(line) = Self::first_line(&stdout) {
            return Some(line);
        }

        let stderr = String::from_utf8_lossy(&output.stderr);
        Self::first_line(&stderr)
    }

    /// returns the first trimmed non-empty line from `text`.
    fn first_line(text: &str) -> Option<String> {
        text.lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(ToOwned::to_owned)
    }
}
