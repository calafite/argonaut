// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19

//! Linux subprocess capture with bounded nonblocking pipe drainage.

use super::ProcessCapture;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// maximum combined stdout and stderr capture in bytes.
const MAX_CAPTURE_BYTES: usize = 16 * 1024 * 1024;
/// maximum time allowed for forced process cleanup.
const CLEANUP_LIMIT: Duration = Duration::from_millis(100);
/// maximum bytes drained from one pipe during a cleanup turn.
const CLEANUP_READ_BYTES: usize = 64 * 1024;
/// maximum read attempts allowed in one pipe turn.
const DRAIN_READ_LIMIT: usize = 32;
/// interval used when polling process and pipe state.
const POLL_INTERVAL: Duration = Duration::from_millis(5);

/// owns one nonblocking child pipe and its captured bytes.
struct CapturePipe {
    /// child output stream retained until eof or cleanup completion.
    reader: File,
    /// bytes retained within the shared capture budget.
    bytes: Vec<u8>,
    /// whether the writer side has closed.
    ended: bool,
}

/// runs a child in a private process group with bounded output and optional runtime limits.
pub(super) fn run(command: &mut Command, limit: Option<Duration>) -> io::Result<ProcessCapture> {
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let started = Instant::now();
    let deadline = limit.and_then(|duration| started.checked_add(duration));
    let mut child = command.spawn()?;
    let child_id = child.id();
    let mut stdout = match take_pipe(child.stdout.take(), "stdout") {
        Ok(pipe) => pipe,
        Err(error) => return Err(cleanup_unpiped(child_id, error)),
    };
    let mut stderr = match take_pipe(child.stderr.take(), "stderr") {
        Ok(pipe) => pipe,
        Err(error) => {
            drop(stdout);
            return Err(cleanup_unpiped(child_id, error));
        }
    };

    if let Err(error) = set_nonblocking(&stdout) {
        return Err(setup_fail(stdout, stderr, || {
            cleanup_unpiped(child_id, error)
        }));
    }
    if let Err(error) = set_nonblocking(&stderr) {
        return Err(setup_fail(stdout, stderr, || {
            cleanup_unpiped(child_id, error)
        }));
    }

    let mut captured = 0;
    loop {
        let interval = limit
            .map(|duration| {
                duration
                    .saturating_sub(started.elapsed())
                    .min(POLL_INTERVAL)
            })
            .unwrap_or(POLL_INTERVAL);
        if let Err(error) = poll_pipes(&stdout, &stderr, interval) {
            return Err(cleanup_error(child_id, &mut stdout, &mut stderr, error));
        }
        if let Err(error) = drain_pipe(&mut stdout, &mut captured, deadline) {
            return Err(cleanup_error(child_id, &mut stdout, &mut stderr, error));
        }
        if let Err(error) = drain_pipe(&mut stderr, &mut captured, deadline) {
            return Err(cleanup_error(child_id, &mut stdout, &mut stderr, error));
        }

        if captured > MAX_CAPTURE_BYTES {
            let error = io::Error::new(
                io::ErrorKind::InvalidData,
                format!("combined process output exceeds {MAX_CAPTURE_BYTES} bytes"),
            );
            return Err(cleanup_error(child_id, &mut stdout, &mut stderr, error));
        }

        let leader_done = match leader_exited(child_id) {
            Ok(done) => done,
            Err(error) if error.raw_os_error() == Some(libc::ECHILD) => {
                return Err(cleanup_unowned(&mut stdout, &mut stderr, error));
            }
            Err(error) => {
                return Err(cleanup_error(child_id, &mut stdout, &mut stderr, error));
            }
        };
        if leader_done && stdout.ended && stderr.ended {
            let (status, usage) = match reap_child(child_id, Instant::now() + CLEANUP_LIMIT) {
                Ok(metrics) => metrics,
                Err(error) => {
                    return Err(io::Error::other(format!(
                        "child reap failed; process identity was not signalled again: {error}"
                    )));
                }
            };
            return Ok(ProcessCapture {
                output: Output {
                    status,
                    stdout: stdout.bytes,
                    stderr: stderr.bytes,
                },
                usage,
                elapsed: started.elapsed(),
                timed_out: false,
            });
        }

        if limit.is_some_and(|duration| started.elapsed() >= duration) {
            let (status, usage) =
                cleanup_process(child_id, &mut stdout, &mut stderr, "process timeout")?;
            return Ok(ProcessCapture {
                output: Output {
                    status,
                    stdout: stdout.bytes,
                    stderr: stderr.bytes,
                },
                usage,
                elapsed: started.elapsed(),
                timed_out: true,
            });
        }
    }
}

/// takes ownership of a child pipe and places it in a nonblocking capture state.
fn take_pipe<R>(pipe: Option<R>, stream_name: &str) -> io::Result<CapturePipe>
where
    R: IntoRawFd,
{
    let reader =
        pipe.ok_or_else(|| io::Error::other(format!("child {stream_name} pipe was unavailable")))?;
    Ok(CapturePipe {
        reader: unsafe { File::from_raw_fd(reader.into_raw_fd()) },
        bytes: Vec::new(),
        ended: false,
    })
}

/// sets a child pipe to nonblocking mode without changing other descriptor flags.
fn set_nonblocking(pipe: &CapturePipe) -> io::Result<()> {
    let descriptor = pipe.reader.as_raw_fd();
    let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFL) };
    if flags == -1 {
        return Err(io::Error::last_os_error());
    }
    let result = unsafe { libc::fcntl(descriptor, libc::F_SETFL, flags | libc::O_NONBLOCK) };
    if result == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// waits for either pipe to become readable without blocking beyond the poll interval.
fn poll_pipes(stdout: &CapturePipe, stderr: &CapturePipe, interval: Duration) -> io::Result<()> {
    let mut descriptors = [
        libc::pollfd {
            fd: if stdout.ended {
                -1
            } else {
                stdout.reader.as_raw_fd()
            },
            events: libc::POLLIN | libc::POLLHUP | libc::POLLERR,
            revents: 0,
        },
        libc::pollfd {
            fd: if stderr.ended {
                -1
            } else {
                stderr.reader.as_raw_fd()
            },
            events: libc::POLLIN | libc::POLLHUP | libc::POLLERR,
            revents: 0,
        },
    ];
    let timeout_ms = interval.as_millis().min(i32::MAX as u128) as i32;
    let result =
        unsafe { libc::poll(descriptors.as_mut_ptr(), descriptors.len() as _, timeout_ms) };
    if result == -1 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            return Ok(());
        }
        return Err(error);
    }
    Ok(())
}

/// drains available output while enforcing the shared cap and runtime deadline.
fn drain_pipe(
    pipe: &mut CapturePipe,
    captured: &mut usize,
    deadline: Option<Instant>,
) -> io::Result<()> {
    let byte_limit = MAX_CAPTURE_BYTES
        .saturating_sub(*captured)
        .saturating_add(1);
    let mut clock = Instant::now;
    drain_turn(
        &mut pipe.reader,
        &mut pipe.ended,
        byte_limit,
        deadline,
        &mut clock,
        Some((&mut pipe.bytes, captured)),
    )
    .map(|_| ())
}

/// reads one bounded pipe turn, preserving captured bytes and checking deadlines per attempt.
fn drain_turn<R, C>(
    reader: &mut R,
    ended: &mut bool,
    byte_limit: usize,
    deadline: Option<Instant>,
    clock: &mut C,
    mut capture: Option<(&mut Vec<u8>, &mut usize)>,
) -> io::Result<usize>
where
    R: Read,
    C: FnMut() -> Instant,
{
    let mut buffer = [0_u8; 8192];
    let mut bytes_read = 0;
    for _ in 0..DRAIN_READ_LIMIT {
        if bytes_read >= byte_limit || deadline.is_some_and(|end| clock() >= end) {
            return Ok(bytes_read);
        }
        let read_limit = buffer.len().min(byte_limit - bytes_read);
        match reader.read(&mut buffer[..read_limit]) {
            Ok(0) => {
                *ended = true;
                return Ok(bytes_read);
            }
            Ok(count) => {
                if let Some((output, total)) = capture.as_mut() {
                    output.extend_from_slice(&buffer[..count]);
                    **total = (**total).saturating_add(count);
                }
                bytes_read += count;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(bytes_read),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(bytes_read)
}

/// reports whether the unreaped child has exited.
fn leader_exited(child_id: u32) -> io::Result<bool> {
    let mut information = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
    let result = unsafe {
        libc::waitid(
            libc::P_PID,
            child_id as libc::id_t,
            &mut information,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if result == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { information.si_pid() } != 0)
}

/// terminates only the created process group, retaining the direct child until reaped.
fn terminate_group(child_id: u32) -> io::Result<()> {
    let result = unsafe { libc::kill(-(child_id as libc::pid_t), libc::SIGKILL) };
    if result == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        return Ok(());
    }
    Err(error)
}

/// reaps the retained direct child with resource metrics before the cleanup deadline.
fn reap_child(
    child_id: u32,
    deadline: Instant,
) -> io::Result<(std::process::ExitStatus, libc::rusage)> {
    let mut clock = Instant::now;
    reap_wait(child_id, deadline, &mut clock, |raw_status, usage| {
        let result =
            unsafe { libc::wait4(child_id as libc::pid_t, raw_status, libc::WNOHANG, usage) };
        if result == -1 {
            Err(io::Error::last_os_error())
        } else {
            Ok(result)
        }
    })
}

/// polls a wait operation until the child is reaped or cleanup expires.
fn reap_wait<F, C>(
    child_id: u32,
    deadline: Instant,
    clock: &mut C,
    mut wait: F,
) -> io::Result<(std::process::ExitStatus, libc::rusage)>
where
    F: FnMut(&mut libc::c_int, &mut libc::rusage) -> io::Result<libc::pid_t>,
    C: FnMut() -> Instant,
{
    let mut raw_status = 0;
    let mut usage = unsafe { std::mem::zeroed::<libc::rusage>() };
    loop {
        let now = clock();
        if now >= deadline {
            return Err(io::Error::other(
                "child was not reaped within the cleanup limit",
            ));
        }
        let result = wait(&mut raw_status, &mut usage);
        match result {
            Ok(process_id) if process_id == child_id as libc::pid_t => {
                return Ok((std::process::ExitStatus::from_raw(raw_status), usage));
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
            Ok(_) => {}
        }
        let remaining = deadline.saturating_duration_since(clock());
        if remaining.is_zero() {
            return Err(io::Error::other(
                "child was not reaped within the cleanup limit",
            ));
        }
        thread::sleep(POLL_INTERVAL.min(remaining));
    }
}

/// drains both nonblocking pipes without retaining bytes until eof or cleanup expires.
fn drain_cleanup(
    stdout: &mut CapturePipe,
    stderr: &mut CapturePipe,
    deadline: Instant,
) -> io::Result<()> {
    while !(stdout.ended && stderr.ended) && Instant::now() < deadline {
        let interval = deadline
            .saturating_duration_since(Instant::now())
            .min(POLL_INTERVAL);
        poll_pipes(stdout, stderr, interval)?;
        drain_discard(stdout, deadline)?;
        drain_discard(stderr, deadline)?;
    }
    if stdout.ended && stderr.ended {
        return Ok(());
    }
    Err(io::Error::other(
        "output pipes remained open after group termination",
    ))
}

/// drains available bytes from a pipe until eof or the cleanup deadline.
fn drain_discard(pipe: &mut CapturePipe, deadline: Instant) -> io::Result<()> {
    let mut clock = Instant::now;
    drain_turn(
        &mut pipe.reader,
        &mut pipe.ended,
        CLEANUP_READ_BYTES,
        Some(deadline),
        &mut clock,
        None,
    )
    .map(|_| ())
}

/// closes both child pipes before invoking cleanup after setup failure.
fn setup_fail<F>(stdout: CapturePipe, stderr: CapturePipe, cleanup: F) -> io::Error
where
    F: FnOnce() -> io::Error,
{
    drop(stdout);
    drop(stderr);
    cleanup()
}

/// terminates the newly owned group when capturing its configured pipes fails.
fn cleanup_unpiped(child_id: u32, cause: io::Error) -> io::Error {
    let signal_result = terminate_group(child_id);
    let reap_result = reap_child(child_id, Instant::now() + CLEANUP_LIMIT);
    match (signal_result, reap_result) {
        (Ok(()), Ok(_)) => cause,
        (signal, reap) => io::Error::other(format!(
            "{cause}; cleanup incomplete: signal={:?}, reap={:?}",
            signal.err(),
            reap.err()
        )),
    }
}

/// drains pipes without signalling when the direct-child identity can no longer be trusted.
fn cleanup_unowned(
    stdout: &mut CapturePipe,
    stderr: &mut CapturePipe,
    cause: io::Error,
) -> io::Error {
    let drain_result = drain_cleanup(stdout, stderr, Instant::now() + CLEANUP_LIMIT);
    match drain_result {
        Ok(()) => io::Error::other(format!(
            "{cause}; process identity unavailable, no signal was sent"
        )),
        Err(drain_error) => io::Error::other(format!(
            "{cause}; process identity unavailable, no signal was sent; pipe cleanup incomplete: {drain_error}"
        )),
    }
}

/// terminates the owned group, reaps the leader, and drains pipes before cleanup expires.
fn cleanup_process(
    child_id: u32,
    stdout: &mut CapturePipe,
    stderr: &mut CapturePipe,
    reason: &str,
) -> io::Result<(std::process::ExitStatus, libc::rusage)> {
    let deadline = Instant::now() + CLEANUP_LIMIT;
    let signal_result = terminate_group(child_id);
    let reap_result = reap_child(child_id, deadline);
    let drain_result = drain_cleanup(stdout, stderr, deadline);
    match (signal_result, reap_result, drain_result) {
        (Ok(()), Ok(child_metrics), Ok(())) => Ok(child_metrics),
        (signal, reap, drain) => Err(io::Error::other(format!(
            "{reason}; cleanup incomplete: signal={:?}, reap={:?}, drain={:?}",
            signal.err(),
            reap.err(),
            drain.err()
        ))),
    }
}

/// cleans up the owned group after an error and preserves both failure causes.
fn cleanup_error(
    child_id: u32,
    stdout: &mut CapturePipe,
    stderr: &mut CapturePipe,
    cause: io::Error,
) -> io::Error {
    match cleanup_process(child_id, stdout, stderr, &cause.to_string()) {
        Ok(_) => cause,
        Err(cleanup_error) => io::Error::other(format!("{cause}; {cleanup_error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CLEANUP_READ_BYTES, CapturePipe, DRAIN_READ_LIMIT, drain_turn, reap_wait, setup_fail,
    };
    use std::cell::Cell;
    use std::fs::File;
    use std::io::{self, PipeWriter, Read};
    use std::mem::MaybeUninit;
    use std::os::fd::{AsRawFd, OwnedFd, RawFd};
    use std::time::{Duration, Instant};

    struct PayloadReader {
        /// bytes remaining in the finite readable stream.
        remaining: usize,
        /// total bytes delivered to the cleanup drain.
        bytes_read: usize,
    }

    impl Read for PayloadReader {
        /// returns the remaining fixture bytes or reports a drained pipe.
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let count = self.remaining.min(buffer.len());
            if count == 0 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            buffer[..count].fill(b'x');
            self.remaining -= count;
            self.bytes_read += count;
            Ok(count)
        }
    }

    struct InterruptReader {
        /// number of reads attempted by the drain.
        calls: usize,
        /// number of reads that should return an interruption.
        interrupt_count: usize,
    }

    impl Read for InterruptReader {
        /// returns injected interruptions before reporting that the pipe is drained.
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            self.calls += 1;
            if self.calls <= self.interrupt_count {
                return Err(io::ErrorKind::Interrupted.into());
            }
            Err(io::ErrorKind::WouldBlock.into())
        }
    }

    /// scripted read result used to control capture boundary behavior.
    enum ReadAction {
        /// supplies a short payload to the capture loop.
        Bytes(&'static [u8]),
        /// returns an interrupted system read.
        Interrupt,
        /// reports end of stream.
        End,
        /// reports that no bytes are currently available.
        WouldBlock,
    }

    /// delivers deterministic read outcomes and tracks attempts.
    struct ScriptReader {
        /// ordered read outcomes for the fixture.
        steps: std::collections::VecDeque<ReadAction>,
        /// number of read operations observed.
        calls: usize,
    }

    impl Read for ScriptReader {
        /// returns the next scripted outcome and preserves any unread fixture bytes.
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.calls += 1;
            match self.steps.pop_front().unwrap_or(ReadAction::WouldBlock) {
                ReadAction::Bytes(data) => {
                    let count = data.len().min(buffer.len());
                    buffer[..count].copy_from_slice(&data[..count]);
                    if count < data.len() {
                        self.steps.push_front(ReadAction::Bytes(&data[count..]));
                    }
                    Ok(count)
                }
                ReadAction::Interrupt => Err(io::ErrorKind::Interrupted.into()),
                ReadAction::End => Ok(0),
                ReadAction::WouldBlock => Err(io::ErrorKind::WouldBlock.into()),
            }
        }
    }

    /// verifies a normal drain preserves bytes already read when its runtime deadline arrives.
    #[test]
    fn capture_deadline() {
        let mut reader = ScriptReader {
            steps: [
                ReadAction::Bytes(b"partial"),
                ReadAction::Interrupt,
                ReadAction::Bytes(b"late"),
                ReadAction::End,
            ]
            .into(),
            calls: 0,
        };
        let mut ended = false;
        let mut bytes = Vec::new();
        let mut captured = 0;
        let start = Instant::now();
        let deadline = start + Duration::from_secs(1);
        let mut moments = [start, deadline].into_iter();
        let mut clock = || moments.next().unwrap_or(deadline);

        let result = drain_turn(
            &mut reader,
            &mut ended,
            usize::MAX,
            Some(deadline),
            &mut clock,
            Some((&mut bytes, &mut captured)),
        )
        .unwrap();

        assert_eq!(bytes, b"partial");
        assert_eq!(captured, b"partial".len());
        assert_eq!(result, b"partial".len());
        assert_eq!(reader.calls, 1);
        assert!(!ended);
    }

    /// verifies a normal drain retries one interruption and still records eof.
    #[test]
    fn single_interrupt() {
        let mut reader = ScriptReader {
            steps: [
                ReadAction::Bytes(b"first"),
                ReadAction::Interrupt,
                ReadAction::Bytes(b"second"),
                ReadAction::End,
            ]
            .into(),
            calls: 0,
        };
        let mut ended = false;
        let mut bytes = Vec::new();
        let mut captured = 0;
        let start = Instant::now();
        let deadline = start + Duration::from_secs(1);
        let mut clock = || start;

        let result = drain_turn(
            &mut reader,
            &mut ended,
            usize::MAX,
            Some(deadline),
            &mut clock,
            Some((&mut bytes, &mut captured)),
        )
        .unwrap();

        assert_eq!(bytes, b"firstsecond");
        assert_eq!(captured, bytes.len());
        assert_eq!(result, bytes.len());
        assert_eq!(reader.calls, 4);
        assert!(ended);
    }

    /// verifies a normal drain yields after its bounded interrupted-read attempts.
    #[test]
    fn interrupt_limit() {
        let mut reader = InterruptReader {
            calls: 0,
            interrupt_count: DRAIN_READ_LIMIT + 1,
        };
        let mut ended = false;
        let start = Instant::now();
        let mut clock = || start;
        let result =
            drain_turn(&mut reader, &mut ended, usize::MAX, None, &mut clock, None).unwrap();

        assert_eq!(result, 0);
        assert_eq!(reader.calls, DRAIN_READ_LIMIT);
        assert!(!ended);
    }

    /// checks that one pipe turn stops at its byte budget even when reads stay ready.
    #[test]
    fn drain_budget() {
        let mut reader = PayloadReader {
            remaining: CLEANUP_READ_BYTES + 1,
            bytes_read: 0,
        };
        let mut ended = false;
        let start = Instant::now();
        let deadline = start + Duration::from_secs(1);
        let mut clock = || start;

        let result = drain_turn(
            &mut reader,
            &mut ended,
            CLEANUP_READ_BYTES,
            Some(deadline),
            &mut clock,
            None,
        )
        .unwrap();

        assert_eq!(result, CLEANUP_READ_BYTES);
        assert_eq!(reader.bytes_read, CLEANUP_READ_BYTES);
        assert!(!ended);
    }

    /// checks that cleanup observes its deadline immediately after an interrupted read.
    #[test]
    fn drain_deadline() {
        let mut reader = InterruptReader {
            calls: 0,
            interrupt_count: 1,
        };
        let start = Instant::now();
        let deadline = start + Duration::from_secs(1);
        let mut moments = [start, deadline].into_iter();
        let mut clock = || moments.next().unwrap_or(deadline);

        let result = drain_turn(
            &mut reader,
            &mut false,
            CLEANUP_READ_BYTES,
            Some(deadline),
            &mut clock,
            None,
        )
        .unwrap();

        assert_eq!(result, 0);
        assert_eq!(reader.calls, 1);
    }

    /// checks that repeated interrupted reads cannot exceed one cleanup turn's attempt budget.
    #[test]
    fn drain_interrupts() {
        let mut reader = InterruptReader {
            calls: 0,
            interrupt_count: DRAIN_READ_LIMIT + 1,
        };
        let start = Instant::now();
        let deadline = start + Duration::from_secs(1);
        let mut clock = || start;

        let result = drain_turn(
            &mut reader,
            &mut false,
            CLEANUP_READ_BYTES,
            Some(deadline),
            &mut clock,
            None,
        )
        .unwrap();

        assert_eq!(result, 0);
        assert_eq!(reader.calls, DRAIN_READ_LIMIT);
    }

    /// checks both pipe descriptors are closed before setup-failure cleanup begins.
    ///
    /// each reader is a real pipe whose writer stays open for the whole test, so the pipe
    /// identity cannot be recycled by another test thread that reuses a descriptor number.
    #[test]
    fn setup_closed() {
        let (stdout, stdout_writer) = pipe_files();
        let (stderr, stderr_writer) = pipe_files();
        let stdout_probe = DescriptorProbe::new(&stdout);
        let stderr_probe = DescriptorProbe::new(&stderr);
        assert!(stdout_probe.is_open());
        assert!(stderr_probe.is_open());
        let pipes_closed = Cell::new(false);

        let error = setup_fail(capture_pipe(stdout), capture_pipe(stderr), || {
            pipes_closed.set(!stdout_probe.is_open() && !stderr_probe.is_open());
            io::Error::other("injected setup error")
        });

        assert!(pipes_closed.get());
        assert_eq!(error.to_string(), "injected setup error");
        drop((stdout_writer, stderr_writer));
    }

    /// checks the probe reports a live pipe as open and a dropped one as closed.
    #[test]
    fn probe_tracks() {
        let (reader, writer) = pipe_files();
        let probe = DescriptorProbe::new(&reader);

        assert!(probe.is_open());
        drop(reader);

        assert!(!probe.is_open());
        drop(writer);
    }

    /// checks the probe does not mistake an unrelated file on the same descriptor number.
    #[test]
    fn probe_identity() {
        let (reader, writer) = pipe_files();
        let probe = DescriptorProbe::new(&reader);
        let (other, other_writer) = pipe_files();
        let other_probe = DescriptorProbe {
            descriptor: other.as_raw_fd(),
            identity: probe.identity,
        };

        assert!(!other_probe.is_open());
        drop((reader, writer, other, other_writer));
    }

    /// checks reaping observes the cleanup deadline after an interrupted wait.
    #[test]
    fn reap_deadline() {
        let start = Instant::now();
        let deadline = start + Duration::from_secs(1);
        let mut moments = [start, deadline].into_iter();
        let mut clock = || moments.next().unwrap_or(deadline);
        let wait_calls = Cell::new(0);

        let result = reap_wait(42, deadline, &mut clock, |_, _| {
            let calls = wait_calls.get() + 1;
            wait_calls.set(calls);
            if calls == 1 {
                Err(io::ErrorKind::Interrupted.into())
            } else {
                Ok(0)
            }
        });

        assert!(result.is_err());
        assert_eq!(wait_calls.get(), 1);
    }

    /// identifies one open pipe by descriptor number plus device and inode.
    struct DescriptorProbe {
        /// descriptor number the probe inspects.
        descriptor: RawFd,
        /// device and inode of the pipe observed when the probe was created.
        identity: (libc::dev_t, libc::ino_t),
    }

    impl DescriptorProbe {
        /// records the identity of an open file so later checks survive number reuse.
        fn new(file: &File) -> Self {
            let descriptor = file.as_raw_fd();
            let identity = file_identity(descriptor).expect("fstat on an open pipe");
            Self {
                descriptor,
                identity,
            }
        }

        /// reports whether the descriptor still refers to the recorded pipe.
        ///
        /// a closed number, or one reused by an unrelated file, counts as not open. any other
        /// system error fails the test because it proves nothing about the descriptor.
        fn is_open(&self) -> bool {
            match file_identity(self.descriptor) {
                Ok(identity) => identity == self.identity,
                Err(error) if error.raw_os_error() == Some(libc::EBADF) => false,
                Err(error) => panic!("unexpected fstat failure: {error}"),
            }
        }
    }

    /// reads the device and inode of a descriptor.
    ///
    /// failure: returns the system error, which is EBADF when the descriptor is closed.
    fn file_identity(descriptor: RawFd) -> io::Result<(libc::dev_t, libc::ino_t)> {
        let mut status = MaybeUninit::<libc::stat>::zeroed();
        let result = unsafe { libc::fstat(descriptor, status.as_mut_ptr()) };
        if result == -1 {
            return Err(io::Error::last_os_error());
        }
        let status = unsafe { status.assume_init() };
        Ok((status.st_dev, status.st_ino))
    }

    /// creates a pipe and returns its read end as a file with the write end kept by the caller.
    fn pipe_files() -> (File, PipeWriter) {
        let (reader, writer) = io::pipe().expect("create pipe");
        (File::from(OwnedFd::from(reader)), writer)
    }

    /// wraps a reader in an empty capture pipe.
    fn capture_pipe(reader: File) -> CapturePipe {
        CapturePipe {
            reader,
            bytes: Vec::new(),
            ended: false,
        }
    }
}
