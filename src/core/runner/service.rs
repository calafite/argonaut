// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19

//! runner services for interactive and captured binary execution.

use super::execution;
use super::tracer::CrashTracer;
use crate::core::compiler::Compiler;
use crate::core::sandbox::SandboxConfig;
use crate::utils::paths::ProjectLayout;
use crate::utils::ui::Ui;
use anyhow::Result;
use inquire::Confirm;
use libc::{RUSAGE_CHILDREN, SIGABRT, SIGBUS, SIGFPE, SIGILL, SIGSEGV, getrusage, rusage};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Instant;

/// options controlling child process limits, sandbox behavior, and output handling.
#[derive(Debug, Clone, Copy)]
pub struct RunnerFlags {
    /// maximum number of backtrace frames displayed on crash.
    pub bt_limit: usize,
    /// buffer size in bytes used when streaming interactive stdout/stderr.
    pub io_buf_size: usize,
    /// optional memory limit in megabytes enforced via `RLIMIT_AS` and RSS checks.
    pub memory_limit_mb: Option<usize>,
    /// optional wall-clock timeout in milliseconds for captured executions.
    pub time_limit_ms: Option<u64>,
    /// whether the child sandbox permits thread creation syscalls (`clone`, `clone3`).
    pub allow_threads: bool,
    /// whether to skip setting `RLIMIT_AS` (required for ASan/UBSan shadow memory).
    pub skip_rlimit_as: bool,
    /// whether to suppress printing the `[input]` metadata line before running.
    pub quiet_meta: bool,
}

impl Default for RunnerFlags {
    /// returns default runner flags with no time/memory limits and strict sandboxing.
    fn default() -> Self {
        Self {
            bt_limit: 30,
            io_buf_size: 8224,
            memory_limit_mb: None,
            time_limit_ms: None,
            allow_threads: false,
            skip_rlimit_as: false,
            quiet_meta: false,
        }
    }
}

/// captured outcome, resource usage, and signal metadata from a child execution.
pub struct ExecutionResult {
    /// exit status reported by `wait4`.
    pub status: std::process::ExitStatus,
    /// decoded standard output produced by the child.
    pub stdout: String,
    /// decoded standard error produced by the child.
    pub stderr: String,
    /// child CPU time in nanoseconds, falling back to wall time when zero.
    pub time_nanos: u128,
    /// peak resident set size reported by `rusage::ru_maxrss` in kilobytes.
    pub peak_memory_kb: u64,
    /// whether the child exceeded `time_limit_ms` and was killed with `SIGKILL`.
    pub timed_out: bool,
    /// terminating Unix signal number, if the child died due to a signal.
    pub signal: Option<i32>,
}

/// coordinates sandboxed execution, resource metering, and GDB crash tracing for binaries.
pub struct Runner;

impl Runner {
    /// returns the default `in.txt` path associated with `binary`.
    fn input_file(binary: &Path) -> PathBuf {
        ProjectLayout::from_binary(binary).default_input()
    }

    /// detects whether `binary` was built with AddressSanitizer or UndefinedBehaviorSanitizer.
    pub fn has_sanitizer(binary: &Path) -> bool {
        if let Some(meta) = Compiler::read_meta(binary) {
            return meta.sanitizers;
        }

        let bytes = match fs::read(binary) {
            Ok(data) => data,
            Err(_) => return false,
        };

        Self::has_marker(&bytes)
    }

    /// scans `bytes` in a single pass for ASan or UBSan runtime symbol markers.
    fn has_marker(bytes: &[u8]) -> bool {
        const ASAN_MARKER: &[u8] = b"__asan_init";
        const UBSAN_MARKER: &[u8] = b"__ubsan_handle";
        let mut index = 0;

        while index + ASAN_MARKER.len() <= bytes.len() {
            if bytes[index] == b'_' && bytes[index + 1] == b'_' {
                let tail = &bytes[index..];
                if tail.starts_with(ASAN_MARKER) || tail.starts_with(UBSAN_MARKER) {
                    return true;
                }
            }
            index += 1;
        }

        false
    }

    /// resolves whether stdin should come from the default input file or interactive terminal.
    pub fn resolve_input(binary: &Path, force_input: bool, no_input: bool) -> Result<bool> {
        if force_input {
            return Ok(true);
        }

        if no_input {
            return Ok(false);
        }

        let input_file = Self::input_file(binary);
        if input_file.exists() {
            let prompt = format!("Found {}. Use it for stdin?", input_file.display());
            let choice = Confirm::new(&prompt).with_default(true).prompt()?;
            Ok(choice)
        } else {
            Ok(false)
        }
    }

    /// runs `binary` interactively or with `in.txt`, adapting sandbox flags for sanitizer builds.
    ///
    /// detects AddressSanitizer or UndefinedBehaviorSanitizer instrumentation via
    /// [`Self::has_sanitizer`] and sets [`RunnerFlags::allow_threads`] and
    /// [`RunnerFlags::skip_rlimit_as`] accordingly before streaming child output.
    pub fn run(binary: &Path, use_file: bool) -> Result<()> {
        let has_sanitizer = Self::has_sanitizer(binary);
        let flags = RunnerFlags {
            allow_threads: has_sanitizer,
            skip_rlimit_as: has_sanitizer,
            ..RunnerFlags::default()
        };
        Self::with_flags(binary, use_file, flags)
    }

    /// streams `binary` output directly to the terminal and displays timing or crash traces.
    fn with_flags(binary: &Path, use_file: bool, flags: RunnerFlags) -> Result<()> {
        let input_file = Self::input_file(binary);
        let mut child_command = Self::child_command(binary, use_file, &input_file, flags)?;

        println!();

        #[cfg(unix)]
        let start_ns = Self::children_nanos();
        let start = Instant::now();
        let mut child = child_command.spawn()?;

        let child_stdout = child.stdout.take().expect("Failed to open stdout");
        let child_stderr = child.stderr.take().expect("Failed to open stderr");

        let stdout_thread =
            Self::stream_thread(child_stdout, io::stdout(), flags.io_buf_size, b"\x1b[1;93m");
        let stderr_thread =
            Self::stream_thread(child_stderr, io::stderr(), flags.io_buf_size, b"\x1b[1;91m");

        let status = child.wait()?;
        let wall_nanos = start.elapsed().as_nanos();

        #[cfg(unix)]
        let cpu_nanos = Self::children_nanos().saturating_sub(start_ns);
        let execution_time = if use_file { wall_nanos } else { cpu_nanos };

        if stdout_thread.join().is_err() {
            Ui::fail("stdout thread panicked on join.");
        }
        if stderr_thread.join().is_err() {
            Ui::fail("stderr thread panicked on join.");
        }

        println!();

        Self::handle_exit(binary, use_file, status, execution_time, flags)
    }

    /// executes `binary` with `input_file` on stdin, capturing output, timing, and peak RSS.
    pub fn run_captured(
        binary: &Path,
        input_file: &Path,
        flags: RunnerFlags,
    ) -> Result<ExecutionResult> {
        Self::run_args(binary, &[], input_file, flags)
    }

    /// executes `binary` with command-line `args` and `input_file` on stdin, capturing output, timing, and peak RSS.
    pub fn run_args(
        binary: &Path,
        args: &[String],
        input_file: &Path,
        flags: RunnerFlags,
    ) -> Result<ExecutionResult> {
        execution::run_args(binary, args, input_file, flags)
    }

    /// spawns a thread that drains all bytes from `reader` until EOF to avoid pipe deadlocks.
    pub(crate) fn drain_pipe<R>(reader: R) -> thread::JoinHandle<io::Result<Vec<u8>>>
    where
        R: Read + Send + 'static,
    {
        execution::drain_pipe(reader)
    }

    /// disables LeakSanitizer in `ASAN_OPTIONS` on `command` unless `detect_leaks=` is already set.
    ///
    /// LeakSanitizer requires `ptrace` permissions restricted by the seccomp sandbox, so this
    /// preserves any existing `ASAN_OPTIONS` directives while appending or setting `detect_leaks=0`.
    #[cfg(target_os = "linux")]
    fn apply_asan(command: &mut Command) {
        let value = match std::env::var("ASAN_OPTIONS") {
            Ok(existing) => {
                if existing.contains("detect_leaks=") {
                    return;
                }
                if existing.is_empty() {
                    "detect_leaks=0".to_string()
                } else {
                    format!("{existing}:detect_leaks=0")
                }
            }
            Err(_) => "detect_leaks=0".to_string(),
        };
        command.env("ASAN_OPTIONS", value);
    }

    /// applies deterministic thread environment variables, sanitizer options, seccomp sandbox, and limits to `command`.
    pub(crate) fn apply_sandbox(command: &mut Command, flags: RunnerFlags) {
        command.env("OMP_NUM_THREADS", "1");
        command.env("MKL_NUM_THREADS", "1");
        command.env("OPENBLAS_NUM_THREADS", "1");
        command.env("VECLIB_MAXIMUM_THREADS", "1");
        command.env("NUMEXPR_NUM_THREADS", "1");

        #[cfg(target_os = "linux")]
        Self::apply_asan(command);

        #[cfg(unix)]
        {
            unsafe {
                let memory_limit = flags.memory_limit_mb;
                let skip_rlimit = flags.skip_rlimit_as;
                let allow_threads = flags.allow_threads;
                let closure = move || {
                    #[cfg(target_os = "linux")]
                    {
                        let sandbox_config = SandboxConfig { allow_threads };
                        if let Err(error) = crate::core::sandbox::apply_sandbox(sandbox_config) {
                            let kind = io::ErrorKind::PermissionDenied;
                            return Err(io::Error::new(kind, error));
                        }
                    }
                    Self::apply_limits(memory_limit, skip_rlimit)?;
                    Ok(())
                };
                command.pre_exec(closure);
            }
        }
    }

    /// configures a `Command` with deterministic thread envs, sanitizer env, pre-exec sandbox/limits, and stdio.
    pub(super) fn child_command(
        binary: &Path,
        use_file: bool,
        input_file: &Path,
        flags: RunnerFlags,
    ) -> Result<Command> {
        let mut child_command = Command::new(binary);
        Self::apply_sandbox(&mut child_command, flags);

        if use_file {
            if !input_file.exists() {
                return Err(anyhow::anyhow!("{} not found", input_file.display()));
            }
            if !flags.quiet_meta {
                Ui::meta("input", input_file.display());
            }
            let file = File::open(input_file)?;
            child_command.stdin(Stdio::from(file));
        } else {
            if !flags.quiet_meta {
                Ui::meta("input", "interactive");
            }
            child_command.stdin(Stdio::inherit());
        }

        child_command.stdout(Stdio::piped());
        child_command.stderr(Stdio::piped());
        Ok(child_command)
    }

    /// applies optional `RLIMIT_AS` memory limits and non-fatal single-cpu affinity in `pre_exec`.
    #[cfg(unix)]
    fn apply_limits(memory_limit: Option<usize>, skip_rlimit: bool) -> Result<(), io::Error> {
        let effective_limit = if skip_rlimit { None } else { memory_limit };
        if let Some(limit_mb) = effective_limit {
            let limit_bytes = (limit_mb as u64).saturating_mul(1024 * 1024);
            let rlimit = libc::rlimit {
                rlim_cur: limit_bytes,
                rlim_max: limit_bytes,
            };
            unsafe {
                if libc::setrlimit(libc::RLIMIT_AS, &rlimit) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
        }

        #[cfg(target_os = "linux")]
        unsafe {
            let mut allowed: libc::cpu_set_t = std::mem::zeroed();
            let set_size = std::mem::size_of::<libc::cpu_set_t>();
            if libc::sched_getaffinity(0, set_size, &mut allowed) == 0 {
                let mut chosen_cpu = None;
                for cpu in 0..libc::CPU_SETSIZE as usize {
                    if libc::CPU_ISSET(cpu, &allowed) {
                        chosen_cpu = Some(cpu);
                        break;
                    }
                }
                if let Some(cpu) = chosen_cpu {
                    let mut allowed_single: libc::cpu_set_t = std::mem::zeroed();
                    libc::CPU_SET(cpu, &mut allowed_single);
                    let _ = libc::sched_setaffinity(0, set_size, &allowed_single);
                }
            }
        }

        Ok(())
    }

    /// prints runtime and invokes crash tracing when a streamed child exits abnormally.
    fn handle_exit(
        binary: &Path,
        use_file: bool,
        status: std::process::ExitStatus,
        execution_time: u128,
        flags: RunnerFlags,
    ) -> Result<()> {
        Ui::time(execution_time);

        if status.success() {
            return Ok(());
        }

        #[cfg(unix)]
        {
            if let Some(signal) = status.signal() {
                let description = match signal {
                    SIGILL => "SIGILL (Illegal Instruction)",
                    SIGABRT => "SIGABRT (Aborted / Failed Assertion)",
                    SIGBUS => "SIGBUS (Bus Error / Misaligned Address)",
                    SIGFPE => "SIGFPE (Division by Zero / Float Trap)",
                    SIGSEGV => "SIGSEGV (Segmentation Fault)",
                    _ => "",
                };

                if !description.is_empty() {
                    CrashTracer::print_trace(binary, use_file, flags.bt_limit);
                    return Err(anyhow::anyhow!("process terminated by {description}"));
                }
            }
        }

        Err(anyhow::anyhow!("process exited with {}", status))
    }

    /// collects and prints a GDB crash trace redirecting stdin from `input_path` or `/dev/null`.
    pub fn trace_input(binary: &Path, input_path: Option<&Path>, bt_limit: usize) {
        CrashTracer::trace_input(binary, input_path, bt_limit);
    }

    /// spawns a thread forwarding chunks from `reader` into `writer` wrapped in `color_prefix`.
    fn stream_thread<R, W>(
        mut reader: R,
        mut writer: W,
        buffer_size: usize,
        color_prefix: &'static [u8],
    ) -> thread::JoinHandle<()>
    where
        R: Read + Send + 'static,
        W: Write + Send + 'static,
    {
        thread::spawn(move || {
            let mut buffer = vec![0u8; buffer_size];
            while let Ok(bytes_read) = reader.read(&mut buffer) {
                if bytes_read == 0 {
                    break;
                }
                let _ = writer.write_all(color_prefix);
                let _ = writer.write_all(&buffer[..bytes_read]);
                let _ = writer.write_all(b"\x1b[0m");
                let _ = writer.flush();
            }
        })
    }

    /// queries cumulative user and system CPU nanoseconds across all reaped child processes.
    #[cfg(unix)]
    fn children_nanos() -> u128 {
        let mut usage = std::mem::MaybeUninit::<rusage>::uninit();
        unsafe {
            if getrusage(RUSAGE_CHILDREN, usage.as_mut_ptr()) == 0 {
                let usage = usage.assume_init();
                execution::rusage_nanos(&usage)
            } else {
                0
            }
        }
    }
}

/// tests for runner service behavior.
#[cfg(test)]
mod tests;
