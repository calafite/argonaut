// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19

use std::fs;
use std::io;
#[cfg(not(target_os = "linux"))]
use std::io::Read;
use std::path::{Path, PathBuf};
#[cfg(not(target_os = "linux"))]
use std::process::Stdio;
use std::process::{Command, Output};
#[cfg(not(target_os = "linux"))]
use std::thread::{self, JoinHandle};
use std::time::Duration;
#[cfg(not(target_os = "linux"))]
use std::time::Instant;

#[cfg(target_os = "linux")]
mod capture;

/// subprocess output and resource metrics retained after bounded supervision.
pub(crate) struct ProcessCapture {
    /// exit status and captured output from the supervised process.
    pub(crate) output: Output,
    /// resource usage reported while reaping the direct child.
    pub(crate) usage: libc::rusage,
    /// wall time from spawn start through process and pipe completion.
    pub(crate) elapsed: Duration,
    /// whether termination was caused by the supplied runtime limit.
    pub(crate) timed_out: bool,
}

/// shared utilities for binary lookup, timed subprocess execution, and shell quoting.
pub struct ProcessUtil;

impl ProcessUtil {
    /// resolves an executable by direct path (when multi-component) or by scanning `PATH`.
    pub fn find_binary(name: &str) -> Option<PathBuf> {
        if name.is_empty() {
            return None;
        }

        let direct = Path::new(name);
        if direct.components().count() > 1 {
            if Self::is_executable(direct) {
                return Some(direct.to_path_buf());
            }
            return None;
        }

        let path_env = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path_env) {
            let candidate = dir.join(name);
            if Self::is_executable(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    /// returns `true` when `path` is a regular file with executable permissions.
    pub fn is_executable(path: &Path) -> bool {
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

    /// runs `command` with bounded pipe drainage and returns a timeout when the full operation expires.
    #[cfg(target_os = "linux")]
    pub fn run_timeout(command: &mut Command, limit: Duration) -> io::Result<Output> {
        let capture = Self::run_capture(command, Some(limit))?;
        if capture.timed_out {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("process timed out after {limit:?}"),
            ));
        }
        Ok(capture.output)
    }

    /// runs a child with optional timeout and returns bounded output plus reaped resource usage.
    #[cfg(target_os = "linux")]
    pub(crate) fn run_capture(
        command: &mut Command,
        limit: Option<Duration>,
    ) -> io::Result<ProcessCapture> {
        capture::run(command, limit)
    }

    /// runs `command` with direct-child timeout handling on non-Linux platforms.
    #[cfg(not(target_os = "linux"))]
    pub fn run_timeout(command: &mut Command, limit: Duration) -> io::Result<Output> {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let started = Instant::now();
        let mut child = command.spawn()?;
        #[cfg(unix)]
        let child_id = child.id();
        let out_thread = Self::spawn_reader(child.stdout.take());
        let err_thread = Self::spawn_reader(child.stderr.take());
        let poll_step = Duration::from_millis(5);

        loop {
            let status = child.try_wait()?;
            let readers_done = out_thread.is_finished() && err_thread.is_finished();
            if let (Some(status), true) = (status, readers_done) {
                let stdout = Self::join_reader(out_thread, "stdout")?;
                let stderr = Self::join_reader(err_thread, "stderr")?;
                return Ok(Output {
                    status,
                    stdout,
                    stderr,
                });
            }
            if started.elapsed() >= limit {
                #[cfg(unix)]
                Self::stop_group(child_id)?;
                #[cfg(not(unix))]
                Self::stop_group(&mut child)?;
                Self::reap_child(&mut child)?;
                Self::finish_reader(out_thread, "stdout")?;
                Self::finish_reader(err_thread, "stderr")?;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("process timed out after {limit:?}"),
                ));
            }
            thread::sleep(poll_step.min(limit.saturating_sub(started.elapsed())));
        }
    }

    /// signals only the process group created for the command.
    #[cfg(not(target_os = "linux"))]
    #[cfg(unix)]
    fn stop_group(child_id: u32) -> io::Result<()> {
        let process_group = -(child_id as libc::pid_t);
        let result = unsafe { libc::kill(process_group, libc::SIGKILL) };
        if result == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            return Ok(());
        }
        Err(error)
    }

    /// kills the direct child on platforms without owned process groups.
    #[cfg(not(target_os = "linux"))]
    #[cfg(not(unix))]
    fn stop_group(child: &mut std::process::Child) -> io::Result<()> {
        match child.kill() {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// waits briefly for the killed direct child and reports if it cannot be reaped.
    #[cfg(not(target_os = "linux"))]
    fn reap_child(child: &mut std::process::Child) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_millis(100);
        loop {
            if child.try_wait()?.is_some() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other("timed-out child could not be reaped"));
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// joins a reader within the cleanup deadline and preserves its I/O failure.
    #[cfg(not(target_os = "linux"))]
    fn finish_reader(reader: JoinHandle<io::Result<Vec<u8>>>, name: &str) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_millis(100);
        while !reader.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        if !reader.is_finished() {
            return Err(io::Error::other(format!(
                "{name} reader did not stop after process-group termination"
            )));
        }
        Self::join_reader(reader, name).map(|_| ())
    }

    /// joins a completed reader and preserves its I/O failure.
    #[cfg(not(target_os = "linux"))]
    fn join_reader(reader: JoinHandle<io::Result<Vec<u8>>>, name: &str) -> io::Result<Vec<u8>> {
        reader
            .join()
            .map_err(|_| io::Error::other(format!("{name} reader panicked")))?
    }

    /// spawns a background thread that drains `pipe` to completion.
    #[cfg(not(target_os = "linux"))]
    fn spawn_reader<R: Read + Send + 'static>(pipe: Option<R>) -> JoinHandle<io::Result<Vec<u8>>> {
        thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut reader) = pipe {
                reader.read_to_end(&mut buf)?;
            }
            Ok(buf)
        })
    }

    /// escapes `text` with POSIX single-quote syntax for safe shell interpolation.
    pub fn shell_quote(text: &str) -> String {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::temp::{TempDir, TempFile};
    use std::time::Instant;

    /// verifies `is_executable` checks regular file status and Unix executable bits.
    #[test]
    fn executable_check() {
        let dir = TempDir::create("exec").unwrap();
        assert!(!ProcessUtil::is_executable(dir.path()));

        let missing = dir.path().join("absent");
        assert!(!ProcessUtil::is_executable(&missing));

        let file = TempFile::create("exec", "sh", b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(file.path(), fs::Permissions::from_mode(0o644)).unwrap();
            assert!(!ProcessUtil::is_executable(file.path()));

            fs::set_permissions(file.path(), fs::Permissions::from_mode(0o755)).unwrap();
            assert!(ProcessUtil::is_executable(file.path()));
        }
        #[cfg(not(unix))]
        {
            assert!(ProcessUtil::is_executable(file.path()));
        }
    }

    /// verifies `find_binary` handles direct paths and `PATH` lookups.
    #[test]
    fn binary_lookup() {
        assert!(ProcessUtil::find_binary("").is_none());

        let file = TempFile::create("bin", "sh", b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(file.path(), fs::Permissions::from_mode(0o755)).unwrap();
        }

        let direct = file.path().to_string_lossy();
        assert_eq!(
            ProcessUtil::find_binary(&direct),
            Some(file.path().to_path_buf())
        );

        #[cfg(unix)]
        {
            assert!(ProcessUtil::find_binary("sh").is_some());
        }
    }

    /// verifies `shell_quote` wraps strings in single quotes and escapes inner single quotes.
    #[test]
    fn posix_quoting() {
        assert_eq!(ProcessUtil::shell_quote(""), "''");
        assert_eq!(ProcessUtil::shell_quote("plain"), "'plain'");
        assert_eq!(ProcessUtil::shell_quote("a b"), "'a b'");
        assert_eq!(ProcessUtil::shell_quote("it's $ok"), "'it'\\''s $ok'");
    }

    /// verifies `run_timeout` collects output on fast commands and returns `TimedOut` on slow ones.
    #[test]
    fn timed_execution() {
        #[cfg(unix)]
        {
            let mut fast = Command::new("sh");
            fast.args(["-c", "printf out; printf err >&2"]);
            let output = ProcessUtil::run_timeout(&mut fast, Duration::from_secs(2)).unwrap();
            assert!(output.status.success());
            assert_eq!(output.stdout, b"out");
            assert_eq!(output.stderr, b"err");

            let mut slow = Command::new("sh");
            slow.args(["-c", "sleep 2"]);
            let err = ProcessUtil::run_timeout(&mut slow, Duration::from_millis(40)).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        }
    }

    /// verifies the capture limit accepts output exactly at the aggregate boundary.
    #[cfg(unix)]
    #[test]
    fn cap_boundary() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "head -c 8388608 /dev/zero; head -c 8388608 /dev/zero >&2",
        ]);

        let result = ProcessUtil::run_timeout(&mut command, Duration::from_secs(5)).unwrap();

        assert_eq!(result.stdout.len() + result.stderr.len(), 16 * 1024 * 1024);
    }

    /// verifies output beyond the aggregate boundary fails with a size error.
    #[cfg(unix)]
    #[test]
    fn cap_overflow() {
        let mut command = Command::new("sh");
        command.args(["-c", "head -c 16777217 /dev/zero"]);

        let result = ProcessUtil::run_timeout(&mut command, Duration::from_secs(5));

        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    /// verifies timeout cleanup reaps the direct child after terminating its owned group.
    #[cfg(target_os = "linux")]
    #[test]
    fn timeout_reap() {
        let dir = TempDir::create("reap_child").unwrap();
        let pid_path = dir.path().join("pid");
        let mut command = Command::new("sh");
        command.args(["-c", "printf '%s' $$ > \"$1\"; sleep 2", "sh"]);
        command.arg(&pid_path);

        let result = ProcessUtil::run_timeout(&mut command, Duration::from_millis(50));

        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        let child_id = fs::read_to_string(pid_path)
            .unwrap()
            .parse::<libc::pid_t>()
            .unwrap();
        let status = unsafe { libc::kill(child_id, 0) };
        assert_eq!(status, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    }

    /// verifies a running leader cannot extend the deadline through inherited output pipes.
    #[cfg(unix)]
    #[test]
    fn running_timeout() {
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 1 & wait"]);
        let started = Instant::now();

        let result = ProcessUtil::run_timeout(&mut command, Duration::from_millis(50));

        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_millis(300));
    }

    /// verifies a completed leader cannot extend the deadline through inherited output pipes.
    #[cfg(unix)]
    #[test]
    fn completed_timeout() {
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 1 & exit 0"]);
        let started = Instant::now();

        let result = ProcessUtil::run_timeout(&mut command, Duration::from_millis(50));

        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_millis(300));
    }
}
