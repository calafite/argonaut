use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Shared utilities for binary lookup, timed subprocess execution, and shell quoting.
pub struct ProcessUtil;

impl ProcessUtil {
    /// Resolves an executable by direct path (when multi-component) or by scanning `PATH`.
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

    /// Returns `true` when `path` is a regular file with executable permissions.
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

    /// Runs `command` with piped stdout/stderr, killing it and returning `TimedOut` if `limit` elapses.
    pub fn run_timeout(command: &mut Command, limit: Duration) -> io::Result<Output> {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn()?;
        let out_thread = Self::spawn_reader(child.stdout.take());
        let err_thread = Self::spawn_reader(child.stderr.take());

        let started = Instant::now();
        let poll_step = Duration::from_millis(5);

        let status = loop {
            match child.try_wait()? {
                Some(status) => break status,
                None => {
                    if started.elapsed() >= limit {
                        let _ = child.kill();
                        let _ = child.wait();
                        let _ = out_thread.join();
                        let _ = err_thread.join();
                        let err_msg = format!("process timed out after {:?}", limit);
                        return Err(io::Error::new(io::ErrorKind::TimedOut, err_msg));
                    }
                    thread::sleep(poll_step);
                }
            }
        };

        let stdout = out_thread
            .join()
            .map_err(|_| io::Error::other("stdout reader panicked"))??;
        let stderr = err_thread
            .join()
            .map_err(|_| io::Error::other("stderr reader panicked"))??;

        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }

    /// Spawns a background thread that drains `pipe` to completion.
    fn spawn_reader<R: Read + Send + 'static>(pipe: Option<R>) -> JoinHandle<io::Result<Vec<u8>>> {
        thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut reader) = pipe {
                reader.read_to_end(&mut buf)?;
            }
            Ok(buf)
        })
    }

    /// Escapes `text` with POSIX single-quote syntax for safe shell interpolation.
    pub fn shell_quote(text: &str) -> String {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::temp::{TempDir, TempFile};

    /// Verifies `is_executable` checks regular file status and Unix executable bits.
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

    /// Verifies `find_binary` handles direct paths and `PATH` lookups.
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

    /// Verifies `shell_quote` wraps strings in single quotes and escapes inner single quotes.
    #[test]
    fn posix_quoting() {
        assert_eq!(ProcessUtil::shell_quote(""), "''");
        assert_eq!(ProcessUtil::shell_quote("plain"), "'plain'");
        assert_eq!(ProcessUtil::shell_quote("a b"), "'a b'");
        assert_eq!(ProcessUtil::shell_quote("it's $ok"), "'it'\\''s $ok'");
    }

    /// Verifies `run_timeout` collects output on fast commands and returns `TimedOut` on slow ones.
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
}
