use crate::core::compiler::Compiler;
use crate::core::sandbox::SandboxConfig;
use crate::utils::paths::ProjectLayout;
use crate::utils::ui::Ui;
use anyhow::Result;
use colored::Colorize;
use inquire::Confirm;
use libc::{RUSAGE_CHILDREN, SIGABRT, SIGBUS, SIGFPE, SIGILL, SIGSEGV, getrusage, rusage};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Timeout applied to GDB subprocesses during automated crash tracing.
const GDB_TIMEOUT: Duration = Duration::from_secs(10);

/// Options controlling child process limits, sandbox behavior, and output handling.
#[derive(Debug, Clone, Copy)]
pub struct RunnerFlags {
    /// Maximum number of backtrace frames displayed on crash.
    pub bt_limit: usize,
    /// Buffer size in bytes used when streaming interactive stdout/stderr.
    pub io_buf_size: usize,
    /// Optional memory limit in megabytes enforced via `RLIMIT_AS` and RSS checks.
    pub memory_limit_mb: Option<usize>,
    /// Optional wall-clock timeout in milliseconds for captured executions.
    pub time_limit_ms: Option<u64>,
    /// Whether the child sandbox permits thread creation syscalls (`clone`, `clone3`).
    pub allow_threads: bool,
    /// Whether to skip setting `RLIMIT_AS` (required for ASan/UBSan shadow memory).
    pub skip_rlimit_as: bool,
    /// Whether to suppress printing the `[input]` metadata line before running.
    pub quiet_meta: bool,
}

impl Default for RunnerFlags {
    /// Returns default runner flags with no time/memory limits and strict sandboxing.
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

/// Captured outcome, resource usage, and signal metadata from a child execution.
pub struct ExecutionResult {
    /// Exit status reported by `wait4`.
    pub status: std::process::ExitStatus,
    /// Decoded standard output produced by the child.
    pub stdout: String,
    /// Decoded standard error produced by the child.
    pub stderr: String,
    /// Child CPU time in nanoseconds, falling back to wall time when zero.
    pub time_nanos: u128,
    /// Peak resident set size reported by `rusage::ru_maxrss` in kilobytes.
    pub peak_memory_kb: u64,
    /// Whether the child exceeded `time_limit_ms` and was killed with `SIGKILL`.
    pub timed_out: bool,
    /// Terminating Unix signal number, if the child died due to a signal.
    pub signal: Option<i32>,
}

/// Single stack frame parsed from the structured Python GDB tracer output.
struct PythonTraceFrame {
    /// Demangled or raw symbol name for the frame (`??` when missing).
    func: String,
    /// Source file path or filename reported by GDB (`??` when missing).
    file: String,
    /// Source line number as text (`"0"` when unavailable).
    line_num: String,
    /// Trimmed source line snippet for the crashing frame, if readable.
    code: String,
}

/// Parsed crash report emitted by `tracer.py`.
struct PythonTrace {
    /// Crash description emitted by GDB (`@@ARGO_REASON@@`), if any.
    reason: Option<String>,
    /// Collected stack frames up to `bt_limit`.
    frames: Vec<PythonTraceFrame>,
    /// Whether any frame lacked function or file debug symbols.
    missing_symbols: bool,
}

/// Parsed crash report extracted from plain CLI GDB batch output.
struct FallbackTrace {
    /// Raw `#<index>` backtrace lines.
    frames: Vec<String>,
    /// Signal or termination summary line from GDB.
    crash_reason: String,
    /// Offending source line snippet printed before backtrace frames.
    offending_line: String,
    /// Whether any frame contained `?? ()` indicating missing debug info.
    missing_symbols: bool,
}

/// Coordinates sandboxed execution, resource metering, and GDB crash tracing for binaries.
pub struct Runner;

impl Runner {
    /// Returns the default `in.txt` path associated with `binary`.
    fn input_file(binary: &Path) -> PathBuf {
        ProjectLayout::from_binary(binary).default_input()
    }

    /// Detects whether `binary` was built with AddressSanitizer or UndefinedBehaviorSanitizer.
    pub fn is_sanitizer_binary(binary: &Path) -> bool {
        if let Some(meta) = Compiler::read_build_meta(binary) {
            return meta.sanitizers;
        }

        let bytes = match fs::read(binary) {
            Ok(data) => data,
            Err(_) => return false,
        };

        Self::contains_subslice(&bytes, b"__asan_init")
            || Self::contains_subslice(&bytes, b"__ubsan_handle")
    }

    /// Returns `true` when `needle` appears contiguously inside `haystack`.
    fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
        if needle.is_empty() {
            return true;
        }
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    /// Escapes `arg` using POSIX single-quoting so arbitrary paths remain safe in shell commands.
    pub fn shell_quote(arg: &str) -> String {
        let mut quoted = String::with_capacity(arg.len() + 2);
        quoted.push('\'');
        for ch in arg.chars() {
            if ch == '\'' {
                quoted.push_str("'\\''");
            } else {
                quoted.push(ch);
            }
        }
        quoted.push('\'');
        quoted
    }

    /// Resolves whether stdin should come from the default input file or interactive terminal.
    pub fn resolve_input(binary: &Path, force_input: bool, no_input: bool) -> Result<bool> {
        if force_input {
            return Ok(true);
        }

        if no_input {
            return Ok(false);
        }

        let input_file = Self::input_file(binary);
        if input_file.exists() {
            let choice = Confirm::new(&format!(
                "Found {}. Use it for stdin?",
                input_file.display(),
            ))
            .with_default(true)
            .prompt()?;

            Ok(choice)
        } else {
            Ok(false)
        }
    }

    /// Runs `binary` interactively or with `in.txt`, adapting sandbox flags for sanitizer builds.
    ///
    /// Detects AddressSanitizer or UndefinedBehaviorSanitizer instrumentation via
    /// [`Self::is_sanitizer_binary`] and sets [`RunnerFlags::allow_threads`] and
    /// [`RunnerFlags::skip_rlimit_as`] accordingly before streaming child output.
    pub fn run(binary: &Path, use_file: bool) -> Result<()> {
        let is_san = Self::is_sanitizer_binary(binary);
        let flags = RunnerFlags {
            allow_threads: is_san,
            skip_rlimit_as: is_san,
            ..RunnerFlags::default()
        };
        Self::with_flags(binary, use_file, flags)
    }

    /// Streams `binary` output directly to the terminal and displays timing or crash traces.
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
        let exec_time = if use_file { wall_nanos } else { cpu_nanos };

        if stdout_thread.join().is_err() {
            Ui::fail("stdout thread panicked on join.")
        };

        if stderr_thread.join().is_err() {
            Ui::fail("stderr thread panicked on join.");
        };

        println!();

        Self::handle_exit(binary, use_file, status, exec_time, flags)
    }

    /// Executes `binary` with `input_file` on stdin, capturing output, timing, and peak RSS.
    pub fn execute_captured(
        binary: &Path,
        input_file: &Path,
        flags: RunnerFlags,
    ) -> Result<ExecutionResult> {
        Self::execute_captured_with_args(binary, &[], input_file, flags)
    }

    /// Executes `binary` with command-line `args` and `input_file` on stdin, capturing output, timing, and peak RSS.
    pub fn execute_captured_with_args(
        binary: &Path,
        args: &[String],
        input_file: &Path,
        flags: RunnerFlags,
    ) -> Result<ExecutionResult> {
        let mut child_command = Self::child_command(binary, true, input_file, flags)?;
        child_command.args(args);
        let mut child = child_command.spawn()?;

        let child_stdout = child.stdout.take().expect("Failed to open stdout");
        let child_stderr = child.stderr.take().expect("Failed to open stderr");

        let stdout_thread = Self::drain_pipe(child_stdout);
        let stderr_thread = Self::drain_pipe(child_stderr);

        let pid = child.id() as libc::pid_t;
        let (status, exec_time, peak_memory_kb, timed_out) =
            Self::wait_child_with_timeout(pid, flags.time_limit_ms)?;

        let stdout_bytes = stdout_thread
            .join()
            .map_err(|_| anyhow::anyhow!("stdout reader thread panicked"))??;
        let stderr_bytes = stderr_thread
            .join()
            .map_err(|_| anyhow::anyhow!("stderr reader thread panicked"))??;

        Ok(ExecutionResult {
            status,
            stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
            stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
            time_nanos: exec_time,
            peak_memory_kb,
            timed_out,
            signal: status.signal(),
        })
    }

    /// Spawns a thread that drains all bytes from `reader` until EOF to avoid pipe deadlocks.
    pub(crate) fn drain_pipe<R>(mut reader: R) -> thread::JoinHandle<io::Result<Vec<u8>>>
    where
        R: Read + Send + 'static,
    {
        thread::spawn(move || {
            let mut buffer = Vec::new();
            reader.read_to_end(&mut buffer)?;
            Ok(buffer)
        })
    }

    /// Polls `wait4` for `pid`, killing with `SIGKILL` if `time_limit_ms` is exceeded.
    #[cfg(unix)]
    fn wait_child_with_timeout(
        pid: libc::pid_t,
        time_limit_ms: Option<u64>,
    ) -> Result<(std::process::ExitStatus, u128, u64, bool)> {
        let mut raw_status: libc::c_int = 0;
        let mut usage: rusage = unsafe { std::mem::zeroed() };
        let start = Instant::now();
        let limit = time_limit_ms.map(Duration::from_millis);
        let timed_out: bool;

        loop {
            let ret = unsafe { libc::wait4(pid, &mut raw_status, libc::WNOHANG, &mut usage) };
            if ret == pid {
                timed_out = false;
                break;
            }
            if ret == -1 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(err.into());
            }

            let exceeded_limit = match limit {
                Some(max_dur) => start.elapsed() > max_dur,
                None => false,
            };
            if exceeded_limit {
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
                loop {
                    let reap = unsafe { libc::wait4(pid, &mut raw_status, 0, &mut usage) };
                    if reap == pid {
                        break;
                    }
                    if reap == -1 {
                        let err = io::Error::last_os_error();
                        if err.raw_os_error() == Some(libc::EINTR) {
                            continue;
                        }
                        return Err(err.into());
                    }
                }
                timed_out = true;
                break;
            }

            thread::sleep(Duration::from_millis(1));
        }

        let wall_nanos = start.elapsed().as_nanos();
        let cpu_nanos = Self::rusage_cpu_nanos(&usage);
        let exec_time = if cpu_nanos > 0 { cpu_nanos } else { wall_nanos };

        #[cfg(target_os = "macos")]
        let peak_memory_kb = (usage.ru_maxrss.max(0) as u64) / 1024;
        #[cfg(not(target_os = "macos"))]
        let peak_memory_kb = usage.ru_maxrss.max(0) as u64;

        let status = std::process::ExitStatus::from_raw(raw_status);
        Ok((status, exec_time, peak_memory_kb, timed_out))
    }

    /// Disables LeakSanitizer in `ASAN_OPTIONS` on `command` unless `detect_leaks=` is already set.
    ///
    /// LeakSanitizer requires `ptrace` permissions restricted by the seccomp sandbox, so this
    /// preserves any existing `ASAN_OPTIONS` directives while appending or setting `detect_leaks=0`.
    #[cfg(target_os = "linux")]
    fn apply_sanitizer_env(command: &mut Command) {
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

    /// Applies deterministic thread environment variables, sanitizer options, seccomp sandbox, and limits to `command`.
    pub(crate) fn apply_runtime_sandbox(command: &mut Command, flags: RunnerFlags) {
        command.env("OMP_NUM_THREADS", "1");
        command.env("MKL_NUM_THREADS", "1");
        command.env("OPENBLAS_NUM_THREADS", "1");
        command.env("VECLIB_MAXIMUM_THREADS", "1");
        command.env("NUMEXPR_NUM_THREADS", "1");

        #[cfg(target_os = "linux")]
        Self::apply_sanitizer_env(command);

        #[cfg(unix)]
        {
            unsafe {
                let memory_limit = flags.memory_limit_mb;
                let skip_rlimit_as = flags.skip_rlimit_as;
                let allow_threads = flags.allow_threads;
                let closure = move || {
                    #[cfg(target_os = "linux")]
                    {
                        let sandbox_config = SandboxConfig { allow_threads };
                        if let Err(e) = crate::core::sandbox::apply_sandbox(sandbox_config) {
                            let kind = std::io::ErrorKind::PermissionDenied;
                            return Err(std::io::Error::new(kind, e));
                        }
                    }
                    Self::apply_limits(memory_limit, skip_rlimit_as)?;
                    Ok(())
                };
                command.pre_exec(closure);
            }
        }
    }

    /// Configures a `Command` with deterministic thread envs, sanitizer env, pre-exec sandbox/limits, and stdio.
    fn child_command(
        binary: &Path,
        use_file: bool,
        input_file: &Path,
        flags: RunnerFlags,
    ) -> Result<Command> {
        let mut child_command = Command::new(binary);
        Self::apply_runtime_sandbox(&mut child_command, flags);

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

    /// Applies optional `RLIMIT_AS` memory limits and non-fatal single-CPU affinity in `pre_exec`.
    #[cfg(unix)]
    fn apply_limits(
        memory_limit_mb: Option<usize>,
        skip_rlimit_as: bool,
    ) -> Result<(), std::io::Error> {
        let effective_limit = if skip_rlimit_as {
            None
        } else {
            memory_limit_mb
        };
        if let Some(limit_mb) = effective_limit {
            let limit_bytes = (limit_mb as u64).saturating_mul(1024 * 1024);
            let rlim = libc::rlimit {
                rlim_cur: limit_bytes,
                rlim_max: limit_bytes,
            };
            unsafe {
                if libc::setrlimit(libc::RLIMIT_AS, &rlim) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
        }

        #[cfg(target_os = "linux")]
        unsafe {
            let mut allowed: libc::cpu_set_t = std::mem::zeroed();
            if libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut allowed) == 0
            {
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
                    let _ = libc::sched_setaffinity(
                        0,
                        std::mem::size_of::<libc::cpu_set_t>(),
                        &allowed_single,
                    );
                }
            }
        }

        Ok(())
    }

    /// Prints runtime and invokes crash tracing when a streamed child exits abnormally.
    fn handle_exit(
        binary: &Path,
        use_file: bool,
        status: std::process::ExitStatus,
        exec_time: u128,
        flags: RunnerFlags,
    ) -> Result<()> {
        Ui::time(exec_time);

        if status.success() {
            return Ok(());
        }

        #[cfg(unix)]
        {
            if let Some(signal) = status.signal() {
                let signal_description = match signal {
                    SIGILL => "SIGILL (Illegal Instruction)",
                    SIGABRT => "SIGABRT (Aborted / Failed Assertion)",
                    SIGBUS => "SIGBUS (Bus Error / Misaligned Address)",
                    SIGFPE => "SIGFPE (Division by Zero / Float Trap)",
                    SIGSEGV => "SIGSEGV (Segmentation Fault)",
                    _ => "",
                };

                if !signal_description.is_empty() {
                    Self::print_trace(binary, use_file, flags.bt_limit);
                    return Err(anyhow::anyhow!(
                        "process terminated by {signal_description}"
                    ));
                }
            }
        }

        Err(anyhow::anyhow!("process exited with {}", status))
    }

    /// Writes the embedded `tracer.py` script into `.argo/` and returns its path.
    fn write_tracer(binary: &Path) -> Result<PathBuf> {
        let layout = ProjectLayout::from_binary(binary);
        let cache_dir = layout.cache_dir();
        std::fs::create_dir_all(&cache_dir)?;
        let tracer_path = layout.tracer_script();
        std::fs::write(&tracer_path, include_str!("tracer.py"))?;
        Ok(tracer_path)
    }

    /// Collects and prints a GDB crash trace using either the default `in.txt` or `/dev/null`.
    fn print_trace(binary: &Path, use_file: bool, bt_limit: usize) {
        if use_file {
            let input_path = Self::input_file(binary);
            Self::print_trace_for_input(binary, Some(&input_path), bt_limit);
        } else {
            Self::print_trace_for_input(binary, None, bt_limit);
        }
    }

    /// Collects and prints a GDB crash trace redirecting stdin from `input_path` or `/dev/null`.
    pub fn print_trace_for_input(binary: &Path, input_path: Option<&Path>, bt_limit: usize) {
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

        let out = match Self::run_command_with_timeout(&mut gdb, GDB_TIMEOUT) {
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
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );

        if combined.contains("Python scripting is not supported") || !combined.contains("@@ARGO_") {
            Self::trace_fallback(binary, &input_redirect, bt_limit);
            return;
        }

        let trace = Self::parse_python_trace(&combined);
        Self::print_python_trace(trace);
    }

    /// Executes `command` with piped stdio, killing the child if `timeout` elapses.
    fn run_command_with_timeout(command: &mut Command, timeout: Duration) -> io::Result<Output> {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn()?;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "Failed to capture stdout"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "Failed to capture stderr"))?;

        let stdout_handle = Self::drain_pipe(stdout);
        let stderr_handle = Self::drain_pipe(stderr);

        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if start.elapsed() >= timeout {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(io::ErrorKind::TimedOut, "Command timed out"));
            }
            thread::sleep(Duration::from_millis(10));
        };

        let stdout_bytes = stdout_handle
            .join()
            .map_err(|_| io::Error::other("stdout reader thread panicked"))??;
        let stderr_bytes = stderr_handle
            .join()
            .map_err(|_| io::Error::other("stderr reader thread panicked"))??;

        Ok(Output {
            status,
            stdout: stdout_bytes,
            stderr: stderr_bytes,
        })
    }

    /// Parses structured `@@ARGO_REASON@@` and `@@ARGO_FRAME@@` lines from Python GDB output.
    fn parse_python_trace(output: &str) -> PythonTrace {
        let mut reason = None;
        let mut frames = Vec::new();
        let mut missing_symbols = false;

        for line in output.lines() {
            if let Some(r) = line.strip_prefix("@@ARGO_REASON@@") {
                reason = Some(r.trim().to_string());
            } else if let Some(frame_data) = line.strip_prefix("@@ARGO_FRAME@@") {
                let parts: Vec<&str> = frame_data.splitn(4, "@@").collect();
                if parts.len() == 4 {
                    let func = parts[0].to_string();
                    let file = parts[1].to_string();
                    let line_num = parts[2].to_string();
                    let code = parts[3].to_string();

                    if func == "??" || file == "??" {
                        missing_symbols = true;
                    }

                    frames.push(PythonTraceFrame {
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

    /// Renders a formatted `PythonTrace` report to stdout.
    fn print_python_trace(trace: PythonTrace) {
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

    /// Runs plain GDB CLI backtrace commands when Python GDB scripting is unavailable.
    fn trace_fallback(binary: &Path, input_redirect: &str, bt_limit: usize) {
        let run_redirect = format!(
            "run < {} > /dev/null 2>&1",
            Self::shell_quote(input_redirect)
        );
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

        match Self::run_command_with_timeout(&mut gdb, GDB_TIMEOUT) {
            Ok(output) => {
                let combined = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                let trace = Self::parse_fallback(&combined);
                Self::print_fallback_trace(trace);
            }
            Err(err) if err.kind() == io::ErrorKind::TimedOut => {
                Ui::warn("GDB timed out while collecting fallback crash trace.");
            }
            Err(_) => {}
        }
    }

    /// Extracts crash reason, source line, and stack frames from plain GDB batch output.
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

            if trimmed.starts_with('#')
                && trimmed[1..]
                    .chars()
                    .next()
                    .is_some_and(|character| character.is_ascii_digit())
            {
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

    /// Renders a formatted `FallbackTrace` report to stdout.
    fn print_fallback_trace(trace: FallbackTrace) {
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

    /// Spawns a thread forwarding chunks from `reader` into `writer` wrapped in `color_prefix`.
    fn stream_thread<R, W>(
        mut reader: R,
        mut writer: W,
        buf_size: usize,
        color_prefix: &'static [u8],
    ) -> thread::JoinHandle<()>
    where
        R: Read + Send + 'static,
        W: Write + Send + 'static,
    {
        thread::spawn(move || {
            let mut buffer = vec![0u8; buf_size];
            while let Ok(number) = reader.read(&mut buffer) {
                if number == 0 {
                    break;
                }
                let _ = writer.write_all(color_prefix);
                let _ = writer.write_all(&buffer[..number]);
                let _ = writer.write_all(b"\x1b[0m");
                let _ = writer.flush();
            }
        })
    }

    /// Sums user and system CPU time from a `rusage` struct into nanoseconds.
    #[cfg(unix)]
    fn rusage_cpu_nanos(usage: &rusage) -> u128 {
        let utime = (usage.ru_utime.tv_sec.max(0) as u128) * 1_000_000_000
            + (usage.ru_utime.tv_usec.max(0) as u128) * 1_000;
        let stime = (usage.ru_stime.tv_sec.max(0) as u128) * 1_000_000_000
            + (usage.ru_stime.tv_usec.max(0) as u128) * 1_000;
        utime + stime
    }

    /// Queries cumulative user and system CPU nanoseconds across all reaped child processes.
    #[cfg(unix)]
    fn children_nanos() -> u128 {
        let mut usage = std::mem::MaybeUninit::<rusage>::uninit();
        unsafe {
            if getrusage(RUSAGE_CHILDREN, usage.as_mut_ptr()) == 0 {
                let usage = usage.assume_init();
                Self::rusage_cpu_nanos(&usage)
            } else {
                0
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::compiler::BuildMetadata;
    use std::time::{SystemTime, UNIX_EPOCH};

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
                "argonaut_runner_test_{label}_{}_{}",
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

    /// Locates an executable in `PATH` if available on the host.
    fn find_in_path(name: &str) -> Option<PathBuf> {
        let path_var = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }

    /// Verifies `shell_quote` safely escapes empty strings, spaces, and embedded single quotes.
    #[test]
    fn shell_quote_escapes_special_characters() {
        assert_eq!(Runner::shell_quote(""), "''");
        assert_eq!(Runner::shell_quote("simple.txt"), "'simple.txt'");
        assert_eq!(
            Runner::shell_quote("/tmp/a b/in'1.txt"),
            "'/tmp/a b/in'\\''1.txt'"
        );
    }

    /// Verifies `is_sanitizer_binary` checks build metadata first and falls back to binary symbols.
    #[test]
    fn is_sanitizer_binary_uses_metadata_and_byte_fallback() {
        let workspace = TempWorkspace::new("sanitizer_detect");
        let layout = ProjectLayout::from_source_file(&workspace.path.join("sol.cpp"));
        fs::create_dir_all(layout.cache_dir()).expect("failed to create cache dir");

        let binary = layout.binary("sol");
        fs::write(&binary, b"\x7fELF...__asan_init...").expect("failed to write binary");
        assert!(Runner::is_sanitizer_binary(&binary));

        let plain_bin = workspace.path.join("plain.out");
        fs::write(&plain_bin, b"\x7fELF...main...").expect("failed to write plain binary");
        assert!(!Runner::is_sanitizer_binary(&plain_bin));

        let meta = BuildMetadata {
            source_path: workspace.path.join("sol.cpp"),
            source_mtime_secs: 0,
            compiler: "g++".into(),
            std_version: 20,
            mode: String::new(),
            debug: true,
            sanitizers: false,
            include_dirs: Vec::new(),
        };
        let meta_path = layout.build_meta("sol");
        fs::write(
            &meta_path,
            serde_json::to_string(&meta).expect("failed to serialize metadata"),
        )
        .expect("failed to write meta");
        assert!(!Runner::is_sanitizer_binary(&binary));
    }

    /// Verifies `execute_captured` enforces wall-clock timeouts and drains >64 KB stdout pipes.
    #[test]
    fn execute_captured_handles_timeout_and_large_output() {
        let workspace = TempWorkspace::new("exec_captured");
        let input = workspace.path.join("in.txt");
        fs::write(&input, "").expect("failed to write input");

        if let Some(sleep_bin) = find_in_path("sleep") {
            let sleep_arg_script = workspace.path.join("sleep_wrapper");
            let script = format!(
                "#!/bin/sh\nexec {} 2\n",
                Runner::shell_quote(&sleep_bin.to_string_lossy())
            );
            fs::write(&sleep_arg_script, script).expect("failed to write wrapper");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&sleep_arg_script, fs::Permissions::from_mode(0o755))
                    .expect("failed to chmod wrapper");
            }

            let flags = RunnerFlags {
                time_limit_ms: Some(60),
                quiet_meta: true,
                ..RunnerFlags::default()
            };
            let result = Runner::execute_captured(&sleep_arg_script, &input, flags)
                .expect("execute_captured should succeed on timeout");
            assert!(result.timed_out);
            assert_eq!(result.signal, Some(libc::SIGKILL));
        }

        if let Some(head_bin) = find_in_path("head") {
            let head_wrapper = workspace.path.join("head_wrapper");
            let script = format!(
                "#!/bin/sh\nexec {} -c 131072 /dev/zero\n",
                Runner::shell_quote(&head_bin.to_string_lossy())
            );
            fs::write(&head_wrapper, script).expect("failed to write head wrapper");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&head_wrapper, fs::Permissions::from_mode(0o755))
                    .expect("failed to chmod head wrapper");
            }

            let flags = RunnerFlags {
                time_limit_ms: Some(2000),
                quiet_meta: true,
                ..RunnerFlags::default()
            };
            let result = Runner::execute_captured(&head_wrapper, &input, flags)
                .expect("execute_captured should drain >64KB pipes without deadlock");
            assert!(!result.timed_out);
            assert!(result.status.success());
            assert_eq!(result.stdout.len(), 131072);
        }
    }
}
