/// Automated GDB crash tracing support for abnormal child exits.
mod tracer;

use self::tracer::CrashTracer;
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
use std::time::{Duration, Instant};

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

/// Coordinates sandboxed execution, resource metering, and GDB crash tracing for binaries.
pub struct Runner;

impl Runner {
    /// Returns the default `in.txt` path associated with `binary`.
    fn input_file(binary: &Path) -> PathBuf {
        ProjectLayout::from_binary(binary).default_input()
    }

    /// Detects whether `binary` was built with AddressSanitizer or UndefinedBehaviorSanitizer.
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

    /// Scans `bytes` in a single pass for ASan or UBSan runtime symbol markers.
    fn has_marker(bytes: &[u8]) -> bool {
        const ASAN_MARKER: &[u8] = b"__asan_init";
        const UBSAN_MARKER: &[u8] = b"__ubsan_handle";
        let mut idx = 0;

        while idx + ASAN_MARKER.len() <= bytes.len() {
            if bytes[idx] == b'_' && bytes[idx + 1] == b'_' {
                let tail = &bytes[idx..];
                if tail.starts_with(ASAN_MARKER) || tail.starts_with(UBSAN_MARKER) {
                    return true;
                }
            }
            idx += 1;
        }

        false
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
            let prompt = format!("Found {}. Use it for stdin?", input_file.display());
            let choice = Confirm::new(&prompt).with_default(true).prompt()?;
            Ok(choice)
        } else {
            Ok(false)
        }
    }

    /// Runs `binary` interactively or with `in.txt`, adapting sandbox flags for sanitizer builds.
    ///
    /// Detects AddressSanitizer or UndefinedBehaviorSanitizer instrumentation via
    /// [`Self::has_sanitizer`] and sets [`RunnerFlags::allow_threads`] and
    /// [`RunnerFlags::skip_rlimit_as`] accordingly before streaming child output.
    pub fn run(binary: &Path, use_file: bool) -> Result<()> {
        let is_san = Self::has_sanitizer(binary);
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
            Ui::fail("stdout thread panicked on join.");
        }
        if stderr_thread.join().is_err() {
            Ui::fail("stderr thread panicked on join.");
        }

        println!();

        Self::handle_exit(binary, use_file, status, exec_time, flags)
    }

    /// Executes `binary` with `input_file` on stdin, capturing output, timing, and peak RSS.
    pub fn run_captured(
        binary: &Path,
        input_file: &Path,
        flags: RunnerFlags,
    ) -> Result<ExecutionResult> {
        Self::run_args(binary, &[], input_file, flags)
    }

    /// Executes `binary` with command-line `args` and `input_file` on stdin, capturing output, timing, and peak RSS.
    pub fn run_args(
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
        let (status, exec_time, peak_kb, timed_out) = Self::wait_child(pid, flags.time_limit_ms)?;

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
            peak_memory_kb: peak_kb,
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

    /// Polls `wait4` for `pid`, killing with `SIGKILL` if `time_limit` is exceeded.
    #[cfg(unix)]
    fn wait_child(
        pid: libc::pid_t,
        time_limit: Option<u64>,
    ) -> Result<(std::process::ExitStatus, u128, u64, bool)> {
        let mut raw_status: libc::c_int = 0;
        let mut usage: rusage = unsafe { std::mem::zeroed() };
        let start = Instant::now();
        let limit = time_limit.map(Duration::from_millis);
        let timed_out: bool;

        loop {
            let wait_pid = unsafe { libc::wait4(pid, &mut raw_status, libc::WNOHANG, &mut usage) };
            if wait_pid == pid {
                timed_out = false;
                break;
            }
            if wait_pid == -1 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(err.into());
            }

            let exceeded_limit = match limit {
                Some(max_duration) => start.elapsed() > max_duration,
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
        let cpu_nanos = Self::rusage_nanos(&usage);
        let exec_time = if cpu_nanos > 0 { cpu_nanos } else { wall_nanos };

        #[cfg(target_os = "macos")]
        let peak_kb = (usage.ru_maxrss.max(0) as u64) / 1024;
        #[cfg(not(target_os = "macos"))]
        let peak_kb = usage.ru_maxrss.max(0) as u64;

        let status = std::process::ExitStatus::from_raw(raw_status);
        Ok((status, exec_time, peak_kb, timed_out))
    }

    /// Disables LeakSanitizer in `ASAN_OPTIONS` on `command` unless `detect_leaks=` is already set.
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

    /// Applies deterministic thread environment variables, sanitizer options, seccomp sandbox, and limits to `command`.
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
                        if let Err(err) = crate::core::sandbox::apply_sandbox(sandbox_config) {
                            let kind = io::ErrorKind::PermissionDenied;
                            return Err(io::Error::new(kind, err));
                        }
                    }
                    Self::apply_limits(memory_limit, skip_rlimit)?;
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

    /// Applies optional `RLIMIT_AS` memory limits and non-fatal single-CPU affinity in `pre_exec`.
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

    /// Collects and prints a GDB crash trace redirecting stdin from `input_path` or `/dev/null`.
    pub fn trace_input(binary: &Path, input_path: Option<&Path>, bt_limit: usize) {
        CrashTracer::trace_input(binary, input_path, bt_limit);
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

    /// Sums user and system CPU time from a `rusage` struct into nanoseconds.
    #[cfg(unix)]
    fn rusage_nanos(usage: &rusage) -> u128 {
        let user_nanos = (usage.ru_utime.tv_sec.max(0) as u128) * 1_000_000_000
            + (usage.ru_utime.tv_usec.max(0) as u128) * 1_000;
        let sys_nanos = (usage.ru_stime.tv_sec.max(0) as u128) * 1_000_000_000
            + (usage.ru_stime.tv_usec.max(0) as u128) * 1_000;
        user_nanos + sys_nanos
    }

    /// Queries cumulative user and system CPU nanoseconds across all reaped child processes.
    #[cfg(unix)]
    fn children_nanos() -> u128 {
        let mut usage = std::mem::MaybeUninit::<rusage>::uninit();
        unsafe {
            if getrusage(RUSAGE_CHILDREN, usage.as_mut_ptr()) == 0 {
                let usage = usage.assume_init();
                Self::rusage_nanos(&usage)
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
    use crate::utils::process::ProcessUtil;
    use crate::utils::temp::TempDir;

    /// Verifies `has_sanitizer` checks build metadata first and falls back to binary symbols.
    #[test]
    fn sanitizer_detection() {
        let workspace = TempDir::create("sanitizer_detect").expect("create temp dir");
        let layout = ProjectLayout::from_source(&workspace.path().join("sol.cpp"));
        fs::create_dir_all(layout.cache_dir()).expect("create cache dir");

        let binary = layout.binary("sol");
        fs::write(&binary, b"\x7fELF...__asan_init...").expect("write binary");
        assert!(Runner::has_sanitizer(&binary));

        let plain_bin = workspace.path().join("plain.out");
        fs::write(&plain_bin, b"\x7fELF...main...").expect("write plain binary");
        assert!(!Runner::has_sanitizer(&plain_bin));

        let meta = BuildMetadata {
            source_path: workspace.path().join("sol.cpp"),
            source_mtime_secs: 0,
            compiler: "g++".into(),
            std_version: 20,
            mode: String::new(),
            debug: true,
            sanitizers: false,
            include_dirs: Vec::new(),
        };
        let meta_path = layout.build_meta("sol");
        let json = serde_json::to_string(&meta).expect("serialize metadata");
        fs::write(&meta_path, json).expect("write meta");
        assert!(!Runner::has_sanitizer(&binary));
    }

    /// Verifies `run_captured` enforces wall-clock timeouts and drains >64 KB stdout pipes.
    #[test]
    fn captured_execution() {
        let workspace = TempDir::create("exec_captured").expect("create temp dir");
        let input = workspace.path().join("in.txt");
        fs::write(&input, "").expect("write input");

        if let Some(sleep_bin) = ProcessUtil::find_binary("sleep") {
            let sleep_script = workspace.path().join("sleep_wrapper");
            let quoted_sleep = ProcessUtil::shell_quote(&sleep_bin.to_string_lossy());
            let script = format!("#!/bin/sh\nexec {quoted_sleep} 2\n");
            fs::write(&sleep_script, script).expect("write wrapper");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&sleep_script, fs::Permissions::from_mode(0o755))
                    .expect("chmod wrapper");
            }

            let flags = RunnerFlags {
                time_limit_ms: Some(60),
                quiet_meta: true,
                ..RunnerFlags::default()
            };
            let result = Runner::run_captured(&sleep_script, &input, flags)
                .expect("run_captured should succeed on timeout");
            assert!(result.timed_out);
            assert_eq!(result.signal, Some(libc::SIGKILL));
        }

        if let Some(head_bin) = ProcessUtil::find_binary("head") {
            let head_wrapper = workspace.path().join("head_wrapper");
            let quoted_head = ProcessUtil::shell_quote(&head_bin.to_string_lossy());
            let script = format!("#!/bin/sh\nexec {quoted_head} -c 131072 /dev/zero\n");
            fs::write(&head_wrapper, script).expect("write head wrapper");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&head_wrapper, fs::Permissions::from_mode(0o755))
                    .expect("chmod head wrapper");
            }

            let flags = RunnerFlags {
                time_limit_ms: Some(2000),
                quiet_meta: true,
                ..RunnerFlags::default()
            };
            let result = Runner::run_captured(&head_wrapper, &input, flags)
                .expect("run_captured should drain >64KB pipes without deadlock");
            assert!(!result.timed_out);
            assert!(result.status.success());
            assert_eq!(result.stdout.len(), 131072);
        }
    }
}
