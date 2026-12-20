// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19

//! captured child execution and resource measurement.

use super::{ExecutionResult, Runner, RunnerFlags};
#[cfg(target_os = "linux")]
use crate::utils::process::ProcessUtil;
use anyhow::Result;
use libc::rusage;
use std::io::{self, Read};
use std::os::unix::process::ExitStatusExt;
use std::thread::{self, JoinHandle};
use std::time::Duration;
#[cfg(not(target_os = "linux"))]
use std::time::Instant;

/// runs the configured child through bounded pipe capture and reports its resource usage.
#[cfg(target_os = "linux")]
pub(super) fn run_args(
    binary: &std::path::Path,
    args: &[String],
    input_file: &std::path::Path,
    flags: RunnerFlags,
) -> Result<ExecutionResult> {
    let mut child_command = Runner::child_command(binary, true, input_file, flags)?;
    child_command.args(args);
    let capture = ProcessUtil::run_capture(
        &mut child_command,
        flags.time_limit_ms.map(Duration::from_millis),
    )?;
    let cpu_nanos = rusage_nanos(&capture.usage);
    let elapsed_nanos = capture.elapsed.as_nanos();
    let memory_kb = capture.usage.ru_maxrss.max(0) as u64;

    let status = capture.output.status;
    let signal = status.signal();

    Ok(ExecutionResult {
        status,
        stdout: String::from_utf8_lossy(&capture.output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&capture.output.stderr).into_owned(),
        time_nanos: if cpu_nanos > 0 {
            cpu_nanos
        } else {
            elapsed_nanos
        },
        peak_memory_kb: memory_kb,
        timed_out: capture.timed_out,
        signal,
    })
}

/// runs a child with captured output and direct-child timeout handling outside Linux.
#[cfg(not(target_os = "linux"))]
pub(super) fn run_args(
    binary: &std::path::Path,
    args: &[String],
    input_file: &std::path::Path,
    flags: RunnerFlags,
) -> Result<ExecutionResult> {
    let mut child_command = Runner::child_command(binary, true, input_file, flags)?;
    child_command.args(args);
    let mut child = child_command.spawn()?;
    let child_stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("child stdout pipe was unavailable"))?;
    let child_stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow::anyhow!("child stderr pipe was unavailable"))?;
    let stdout_thread = drain_pipe(child_stdout);
    let stderr_thread = drain_pipe(child_stderr);
    let process_id = child.id() as libc::pid_t;
    let (status, exec_time, memory_kb, timed_out) = wait_child(process_id, flags.limit_ms)?;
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
        peak_memory_kb: memory_kb,
        timed_out,
        signal: status.signal(),
    })
}

/// drains a pipe to eof on a worker thread for callers that still use the shared streaming api.
pub(super) fn drain_pipe<R>(mut reader: R) -> JoinHandle<io::Result<Vec<u8>>>
where
    R: Read + Send + 'static,
{
    thread::spawn(move || {
        let mut buffer = Vec::new();
        reader.read_to_end(&mut buffer)?;
        Ok(buffer)
    })
}

/// polls `wait4`, force-terminates at the deadline, and returns the reaped process metrics.
#[cfg(not(target_os = "linux"))]
fn wait_child(
    process_id: libc::pid_t,
    limit_ms: Option<u64>,
) -> Result<(std::process::ExitStatus, u128, u64, bool)> {
    let mut raw_status: libc::c_int = 0;
    let mut usage: rusage = unsafe { std::mem::zeroed() };
    let started = Instant::now();
    let time_limit = limit_ms.map(Duration::from_millis);
    let timed_out: bool;

    loop {
        let wait_result =
            unsafe { libc::wait4(process_id, &mut raw_status, libc::WNOHANG, &mut usage) };
        if wait_result == process_id {
            timed_out = false;
            break;
        }
        if wait_result == -1 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(error.into());
        }

        let limit_reached = time_limit.is_some_and(|limit| started.elapsed() > limit);
        if limit_reached {
            let signal_result = unsafe { libc::kill(process_id, libc::SIGKILL) };
            if signal_result == -1 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    return Err(error.into());
                }
            }
            reap_child(process_id, &mut raw_status, &mut usage)?;
            timed_out = true;
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }

    let wall_nanos = started.elapsed().as_nanos();
    let cpu_nanos = rusage_nanos(&usage);
    let exec_time = if cpu_nanos > 0 { cpu_nanos } else { wall_nanos };
    #[cfg(target_os = "macos")]
    let memory_kb = (usage.ru_maxrss.max(0) as u64) / 1024;
    #[cfg(not(target_os = "macos"))]
    let memory_kb = usage.ru_maxrss.max(0) as u64;
    let status = std::process::ExitStatus::from_raw(raw_status);
    Ok((status, exec_time, memory_kb, timed_out))
}

/// reaps a killed child while retrying interrupted wait operations.
#[cfg(not(target_os = "linux"))]
fn reap_child(
    process_id: libc::pid_t,
    raw_status: &mut libc::c_int,
    usage: &mut rusage,
) -> Result<()> {
    loop {
        let wait_result = unsafe { libc::wait4(process_id, raw_status, 0, usage) };
        if wait_result == process_id {
            return Ok(());
        }
        if wait_result == -1 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(error.into());
        }
    }
}

/// converts user and system cpu usage into nanoseconds.
pub(super) fn rusage_nanos(usage: &rusage) -> u128 {
    let user_nanos = (usage.ru_utime.tv_sec.max(0) as u128) * 1_000_000_000
        + (usage.ru_utime.tv_usec.max(0) as u128) * 1_000;
    let system_nanos = (usage.ru_stime.tv_sec.max(0) as u128) * 1_000_000_000
        + (usage.ru_stime.tv_usec.max(0) as u128) * 1_000;
    user_nanos + system_nanos
}
