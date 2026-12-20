// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19

use crate::config::settings::Configuration;
use crate::core::compiler::Compiler;
use crate::core::runner::{Runner, RunnerFlags};
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use colored::Colorize;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// configuration parameters governing an interactive solution-vs-judge session.
#[derive(Debug, Clone)]
pub struct InteractConfig {
    /// path to the candidate solution source (`.cpp`/`.s`/`.asm`) or compiled binary.
    pub solution: PathBuf,
    /// path to the interactor judge source (`.cpp`/`.s`/`.asm`) or compiled binary.
    pub interactor: PathBuf,
    /// maximum wall-clock duration in milliseconds before terminating both processes.
    pub time_limit_ms: u64,
    /// optional memory limit in megabytes enforced on the candidate solution.
    pub memory_limit_mb: Option<usize>,
    /// whether to suppress live `>` / `<` transcript output during interaction.
    pub quiet: bool,
    /// additional command-line arguments forwarded to the interactor process.
    pub interactor_args: Vec<String>,
}

/// identifies which process emitted a line in an interactive communication transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptSide {
    /// output line written by the candidate solution and forwarded to the judge.
    Solution,
    /// output line written by the interactor judge and forwarded to the solution.
    Judge,
}

/// single line exchanged between the candidate solution and the interactor judge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptLine {
    /// process that emitted this line.
    pub side: TranscriptSide,
    /// line payload with trailing `\r` and `\n` stripped.
    pub text: String,
}

/// final verdict classifying an interactive session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractVerdict {
    /// both solution and interactor exited cleanly within the time limit.
    Accepted,
    /// solution exited cleanly, but the interactor exited with a non-zero status.
    WrongAnswer,
    /// interaction exceeded `time_limit_ms` and both processes were killed.
    TimeLimitExceeded,
    /// solution exited with a non-zero status or fatal signal before timeout.
    RuntimeError,
}

/// complete execution report returned by [`Interactor::run_interact`].
#[derive(Debug, Clone)]
pub struct InteractOutcome {
    /// classified interactive verdict.
    pub verdict: InteractVerdict,
    /// total wall-clock elapsed time of the interactive session in milliseconds.
    pub elapsed_ms: f64,
    /// chronological transcript of lines exchanged between solution and judge.
    pub transcript: Vec<TranscriptLine>,
    /// captured standard error output from the candidate solution.
    pub solution_stderr: String,
    /// captured standard error output from the interactor judge.
    pub judge_stderr: String,
}

/// interactive judge runner connecting solution and interactor processes over bidirectional pipes.
pub struct Interactor;

impl Interactor {
    /// prepares binaries, runs the sandboxed solution against the interactor, and returns the outcome.
    pub fn run_interact(
        interact_config: InteractConfig,
        app_config: &Configuration,
    ) -> Result<InteractOutcome> {
        let sol_bin = Compiler::prepare_exec(&interact_config.solution, app_config)?;
        let judge_bin = Compiler::prepare_exec(&interact_config.interactor, app_config)?;

        let mut sol_cmd = Self::sol_cmd(&sol_bin, interact_config.memory_limit_mb);
        let mut judge_cmd = Self::judge_cmd(&judge_bin, &interact_config.interactor_args);

        let sol_err = || format!("Failed to spawn solution executable: {}", sol_bin.display());
        let mut sol = sol_cmd.spawn().with_context(sol_err)?;

        let judge_err = || {
            format!(
                "Failed to spawn interactor executable: {}",
                judge_bin.display()
            )
        };
        let mut judge = judge_cmd.spawn().with_context(judge_err)?;

        let sol_stdin = sol
            .stdin
            .take()
            .context("Failed to capture solution stdin")?;
        let sol_stdout = sol
            .stdout
            .take()
            .context("Failed to capture solution stdout")?;
        let sol_stderr = sol
            .stderr
            .take()
            .context("Failed to capture solution stderr")?;

        let judge_stdin = judge
            .stdin
            .take()
            .context("Failed to capture interactor stdin")?;
        let judge_stdout = judge
            .stdout
            .take()
            .context("Failed to capture interactor stdout")?;
        let judge_stderr = judge
            .stderr
            .take()
            .context("Failed to capture interactor stderr")?;

        let start = Instant::now();
        let transcript = Arc::new(Mutex::new(Vec::new()));

        let sol_relay = Self::spawn_relay(
            sol_stdout,
            judge_stdin,
            TranscriptSide::Solution,
            ">",
            interact_config.quiet,
            Arc::clone(&transcript),
        );
        let judge_relay = Self::spawn_relay(
            judge_stdout,
            sol_stdin,
            TranscriptSide::Judge,
            "<",
            interact_config.quiet,
            Arc::clone(&transcript),
        );

        let sol_drain = Runner::drain_pipe(sol_stderr);
        let judge_drain = Runner::drain_pipe(judge_stderr);

        let limit = Duration::from_millis(interact_config.time_limit_ms);
        let (sol_status, judge_status, timed_out) =
            Self::wait_both(&mut sol, &mut judge, start, limit)?;
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;

        sol_relay
            .join()
            .map_err(|_| anyhow::anyhow!("Solution-to-judge relay thread panicked"))?;
        judge_relay
            .join()
            .map_err(|_| anyhow::anyhow!("Judge-to-solution relay thread panicked"))?;

        let sol_bytes = sol_drain
            .join()
            .map_err(|_| anyhow::anyhow!("Solution stderr thread panicked"))??;
        let judge_bytes = judge_drain
            .join()
            .map_err(|_| anyhow::anyhow!("Interactor stderr thread panicked"))??;

        let transcript_lines = match transcript.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };

        let verdict = Self::classify_verdict(timed_out, sol_status, judge_status);

        Ok(InteractOutcome {
            verdict,
            elapsed_ms,
            transcript: transcript_lines,
            solution_stderr: String::from_utf8_lossy(&sol_bytes).into_owned(),
            judge_stderr: String::from_utf8_lossy(&judge_bytes).into_owned(),
        })
    }

    /// runs [`Self::run_interact`], renders verdict/stderr output, and errors unless accepted.
    pub fn execute_interact(
        interact_config: InteractConfig,
        app_config: &Configuration,
    ) -> Result<()> {
        Ui::section("Interactive Session");
        Ui::meta("solution", interact_config.solution.display());
        Ui::meta("interactor", interact_config.interactor.display());
        Ui::meta(
            "time limit",
            format!("{} ms", interact_config.time_limit_ms),
        );
        if let Some(mem_mb) = interact_config.memory_limit_mb {
            Ui::meta("memory", format!("{mem_mb} MB"));
        }
        if !interact_config.quiet {
            println!();
        }

        let outcome = Self::run_interact(interact_config, app_config)?;
        let (code, desc) = Self::verdict_badge(outcome.verdict);

        println!();
        Ui::test_result("interact", code, outcome.elapsed_ms, desc);

        if outcome.verdict == InteractVerdict::Accepted {
            return Ok(());
        }

        Self::print_stderr("solution stderr", &outcome.solution_stderr);
        Self::print_stderr("judge stderr", &outcome.judge_stderr);
        anyhow::bail!("Interactive session failed ({desc})")
    }

    /// configures the candidate solution `Command` with sandbox, limits, thread envs, and piped stdio.
    fn sol_cmd(sol_bin: &Path, mem_mb: Option<usize>) -> Command {
        let is_san = Runner::has_sanitizer(sol_bin);
        let flags = RunnerFlags {
            memory_limit_mb: mem_mb,
            allow_threads: is_san,
            skip_rlimit_as: is_san,
            quiet_meta: true,
            ..RunnerFlags::default()
        };
        let mut cmd = Command::new(sol_bin);
        Runner::apply_sandbox(&mut cmd, flags);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// configures the interactor `Command` with optional arguments and piped stdio.
    fn judge_cmd(judge_bin: &Path, args: &[String]) -> Command {
        let mut cmd = Command::new(judge_bin);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// spawns a thread relaying lines from `reader` to `writer` while recording transcript lines.
    fn spawn_relay<R, W>(
        reader: R,
        mut writer: W,
        side: TranscriptSide,
        prefix: &'static str,
        quiet: bool,
        transcript: Arc<Mutex<Vec<TranscriptLine>>>,
    ) -> thread::JoinHandle<()>
    where
        R: Read + Send + 'static,
        W: Write + Send + 'static,
    {
        thread::spawn(move || {
            let mut buf_reader = BufReader::new(reader);
            let mut line = String::new();
            loop {
                line.clear();
                let bytes = match buf_reader.read_line(&mut line) {
                    Ok(count) => count,
                    Err(_) => break,
                };
                if bytes == 0 {
                    break;
                }
                let trimmed = line.trim_end_matches(&['\r', '\n'][..]).to_string();
                {
                    let mut guard = match transcript.lock() {
                        Ok(guard) => guard,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    guard.push(TranscriptLine {
                        side,
                        text: trimmed.clone(),
                    });
                    if !quiet {
                        println!("{prefix} {trimmed}");
                    }
                }
                if writer.write_all(line.as_bytes()).is_err() {
                    break;
                }
                if writer.flush().is_err() {
                    break;
                }
            }
            drop(writer);
        })
    }

    /// polls both child processes every 1 ms until both exit or `limit` elapses, killing on timeout.
    fn wait_both(
        sol: &mut Child,
        judge: &mut Child,
        start: Instant,
        limit: Duration,
    ) -> Result<(ExitStatus, ExitStatus, bool)> {
        let mut sol_status: Option<ExitStatus> = None;
        let mut judge_status: Option<ExitStatus> = None;
        let mut timed_out = false;

        loop {
            if sol_status.is_none() {
                sol_status = sol.try_wait()?;
            }
            if judge_status.is_none() {
                judge_status = judge.try_wait()?;
            }
            if sol_status.is_some() && judge_status.is_some() {
                break;
            }
            if start.elapsed() > limit {
                timed_out = true;
                Self::kill_children(sol, judge, &mut sol_status, &mut judge_status)?;
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }

        let final_sol = sol_status.context("Missing solution exit status")?;
        let final_judge = judge_status.context("Missing interactor exit status")?;
        Ok((final_sol, final_judge, timed_out))
    }

    /// terminates any child process still running after a timeout and collects its exit status.
    fn kill_children(
        sol: &mut Child,
        judge: &mut Child,
        sol_status: &mut Option<ExitStatus>,
        judge_status: &mut Option<ExitStatus>,
    ) -> Result<()> {
        if sol_status.is_none() {
            let _ = sol.kill();
            *sol_status = Some(sol.wait()?);
        }
        if judge_status.is_none() {
            let _ = judge.kill();
            *judge_status = Some(judge.wait()?);
        }
        Ok(())
    }

    /// classifies the final [`InteractVerdict`] from timeout state and process exit statuses.
    fn classify_verdict(
        timed_out: bool,
        sol_status: ExitStatus,
        judge_status: ExitStatus,
    ) -> InteractVerdict {
        if timed_out {
            InteractVerdict::TimeLimitExceeded
        } else if !sol_status.success() {
            InteractVerdict::RuntimeError
        } else if !judge_status.success() {
            InteractVerdict::WrongAnswer
        } else {
            InteractVerdict::Accepted
        }
    }

    /// maps an [`InteractVerdict`] to its UI badge code and human-readable label.
    fn verdict_badge(verdict: InteractVerdict) -> (&'static str, &'static str) {
        match verdict {
            InteractVerdict::Accepted => ("AC", "Accepted"),
            InteractVerdict::WrongAnswer => ("WA", "Wrong Answer"),
            InteractVerdict::TimeLimitExceeded => ("TLE", "Time Limit Exceeded"),
            InteractVerdict::RuntimeError => ("RTE", "Runtime Error"),
        }
    }

    /// prints a labeled stderr snippet when `stderr` contains non-whitespace output.
    fn print_stderr(label: &str, stderr: &str) {
        let trimmed = stderr.trim();
        if trimmed.is_empty() {
            return;
        }
        Ui::meta(label, "");
        println!("{}", trimmed.dimmed());
    }
}
