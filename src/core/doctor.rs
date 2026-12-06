use crate::core::compiler::Compiler;
use crate::utils::ui::Ui;
use anyhow::Result;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Maximum duration to wait for a `--version` or `-V` probe before terminating the child process.
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Interval between non-blocking child exit checks during a version probe.
const VERSION_PROBE_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Clipboard utility names probed during environment diagnostics.
const CLIPBOARD_TOOLS: [&str; 4] = ["wl-copy", "xclip", "xsel", "pbcopy"];

/// Availability state of an external toolchain executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolStatus {
    /// Executable was located at `path` with an optional reported version line.
    Available {
        /// Resolved filesystem path to the executable.
        path: PathBuf,
        /// First non-empty version string returned by the executable, if any.
        version: Option<String>,
    },
    /// Executable could not be resolved on `PATH` or was not runnable.
    Missing,
}

/// Diagnostic check entry describing a probed toolchain binary and its availability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCheck {
    /// Command name or invocation string probed for the tool.
    pub name: String,
    /// Human-readable description of the role the tool plays in Argonaut.
    pub role: String,
    /// Whether Argonaut core workflows depend on this tool being present.
    pub required: bool,
    /// Resolved availability and version status for this tool.
    pub status: ToolStatus,
}

/// Environment diagnostics service for probing compilers, profilers, debuggers, and system limits.
pub struct Doctor;

impl Doctor {
    /// Resolves `name` on `PATH` and captures its version banner when available.
    pub fn check_tool(name: &str) -> ToolStatus {
        let token = match name.split_whitespace().next() {
            Some(token) => token,
            None => return ToolStatus::Missing,
        };

        let path = match Self::resolve_executable(token) {
            Some(path) => path,
            None => return ToolStatus::Missing,
        };

        let version = Self::probe_version(&path, token);
        ToolStatus::Available { path, version }
    }

    /// Reads `/proc/sys/kernel/perf_event_paranoid` on Linux and returns `(level, allowed)`.
    pub fn perf_paranoid_status() -> Option<(i32, bool)> {
        #[cfg(target_os = "linux")]
        {
            let raw = fs::read_to_string("/proc/sys/kernel/perf_event_paranoid").ok()?;
            let level = raw.trim().parse::<i32>().ok()?;
            Some((level, level <= 1))
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    }

    /// Probes the standard Argonaut C++, debugging, profiling, assembly, and clipboard toolchain.
    pub fn collect_report() -> Vec<ToolCheck> {
        let cross_compiler = Compiler::cross_compiler("g++");
        let specs: [(&str, &str, bool); 14] = [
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

        specs
            .into_iter()
            .map(|(name, role, required)| ToolCheck {
                name: name.to_string(),
                role: role.to_string(),
                required,
                status: Self::check_tool(name),
            })
            .collect()
    }

    /// Runs full environment diagnostics and renders tool, kernel, and clipboard status.
    pub fn execute_doctor() -> Result<()> {
        Ui::section("Environment Diagnostics");

        let report = Self::collect_report();
        for check in &report {
            Self::render_check(check);
        }

        println!();
        Self::render_perf_status();
        Self::render_clipboard_summary(&report);

        Ok(())
    }

    /// Prints a single tool diagnostic line using `Ui::ok`, `Ui::fail`, or `Ui::warn`.
    fn render_check(check: &ToolCheck) {
        match &check.status {
            ToolStatus::Available { path, version } => {
                let detail = match version {
                    Some(ver) => format!("{} ({}, {})", check.role, path.display(), ver),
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

    /// Prints the Linux `perf_event_paranoid` status and remediation command when restricted.
    fn render_perf_status() {
        match Self::perf_paranoid_status() {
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

    /// Prints a summary indicating whether any supported system clipboard utility is installed.
    fn render_clipboard_summary(report: &[ToolCheck]) {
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

    /// Resolves `token` directly if it contains a path separator, or searches `PATH`.
    fn resolve_executable(token: &str) -> Option<PathBuf> {
        let direct = Path::new(token);
        if direct.components().count() > 1 {
            if Self::is_executable_file(direct) {
                return Some(direct.to_path_buf());
            }
            return None;
        }

        let path_env = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path_env) {
            let candidate = dir.join(token);
            if Self::is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    /// Checks whether `path` refers to an existing regular file with executable permissions.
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

    /// Queries `--version` for `path`, falling back to `-V` for `size`.
    fn probe_version(path: &Path, token: &str) -> Option<String> {
        if let Some(version) = Self::run_version_probe(path, "--version") {
            return Some(version);
        }

        let basename = Path::new(token)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(token);
        if basename == "size" {
            return Self::run_version_probe(path, "-V");
        }

        None
    }

    /// Runs `path` with `flag` under a short timeout guard and extracts the first non-empty line.
    fn run_version_probe(path: &Path, flag: &str) -> Option<String> {
        let mut child = Command::new(path)
            .arg(flag)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .ok()?;

        let deadline = Instant::now() + VERSION_PROBE_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return None;
                    }
                    thread::sleep(VERSION_PROBE_POLL_INTERVAL);
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }

        let output = child.wait_with_output().ok()?;
        if !output.status.success() {
            return None;
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        if let Some(line) = Self::first_non_empty_line(&stdout) {
            return Some(line);
        }

        let stderr = String::from_utf8_lossy(&output.stderr);
        Self::first_non_empty_line(&stderr)
    }

    /// Returns the first trimmed non-empty line from `text`.
    fn first_non_empty_line(text: &str) -> Option<String> {
        text.lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(ToOwned::to_owned)
    }
}
