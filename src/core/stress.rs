use crate::config::settings::Configuration;
use crate::core::cases::CaseManager;
use crate::core::compiler::Compiler;
use crate::core::runner::{ExecutionResult, Runner, RunnerFlags};
use crate::core::tester::{TestOptions, Tester};
use crate::utils::paths::ProjectLayout;
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::thread;

/// Default wall-clock safety timeout in milliseconds for generator, brute, and checker runs.
const AUXILIARY_TIMEOUT_MS: u64 = 10_000;

/// Monotonic counter ensuring unique temporary scratch directories across worker threads.
static NEXT_SCRATCH_ID: AtomicU64 = AtomicU64::new(0);

/// Configuration parameters governing a differential stress-testing run.
#[derive(Debug, Clone)]
pub struct StressConfig {
    /// Path to the candidate solution source (`.cpp`/`.s`/`.asm`) or compiled binary.
    pub solution: PathBuf,
    /// Path to the brute-force reference source or compiled binary.
    pub brute: PathBuf,
    /// Path to the test generator source or compiled binary receiving a 1-based seed argument.
    pub generator: PathBuf,
    /// Optional path to a custom checker source or binary receiving `<in> <actual> <expected>`.
    pub checker: Option<PathBuf>,
    /// Total number of generated seeds (`1..=cases`) to execute.
    pub cases: usize,
    /// Maximum number of concurrent worker threads to spawn.
    pub jobs: usize,
    /// Optional per-case wall-clock time limit in milliseconds enforced on the candidate solution.
    pub time_limit_ms: Option<u64>,
    /// Optional memory limit in megabytes enforced on the candidate solution.
    pub memory_limit_mb: Option<usize>,
    /// Optional floating-point comparison tolerance when no custom checker is configured.
    pub eps: Option<f64>,
    /// Whether non-numeric token comparisons ignore ASCII case differences.
    pub ignore_case: bool,
    /// Whether to persist the lowest failing seed's `(input, expected)` pair as a saved test case.
    pub save: bool,
}

/// Result returned by [`StressTester::run_stress`] summarizing pass or counterexample status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StressOutcome {
    /// All generated stress cases matched the reference output within configured constraints.
    Passed {
        /// Total number of stress cases executed.
        cases: usize,
    },
    /// At least one seed failed; reports the lowest failing seed and optional saved case ID.
    Failed {
        /// Lowest 1-based seed that produced a failure.
        seed: usize,
        /// Short verdict label (`WA`, `TLE`, `MLE`, or `RTE`).
        verdict: String,
        /// Human-readable description of the failure cause.
        detail: String,
        /// Generated input that triggered the failure.
        input: String,
        /// Reference output produced by the brute-force binary.
        expected: String,
        /// Standard output captured from the candidate solution.
        actual: String,
        /// Numeric test case ID assigned when `save` is enabled, if saved.
        saved_case_id: Option<u32>,
    },
}

/// Prepared executable path paired with sanitizer instrumentation metadata.
#[derive(Debug, Clone)]
struct PreparedBinary {
    /// Filesystem path to the compiled or prebuilt executable.
    path: PathBuf,
    /// Whether the binary is instrumented with ASan/UBSan.
    is_sanitizer: bool,
}

/// Collection of all prepared executables required for a stress run.
#[derive(Debug, Clone)]
struct PreparedExecutables {
    /// Prepared candidate solution binary.
    solution: PreparedBinary,
    /// Prepared brute-force reference binary.
    brute: PreparedBinary,
    /// Prepared deterministic generator binary.
    generator: PreparedBinary,
    /// Optional prepared custom checker binary.
    checker: Option<PreparedBinary>,
}

/// Counterexample details captured by a worker thread prior to optional fixture saving.
struct StressFailure {
    /// 1-based seed that triggered the failure.
    seed: usize,
    /// Short verdict label (`WA`, `TLE`, `MLE`, or `RTE`).
    verdict: String,
    /// Human-readable description of the failure cause.
    detail: String,
    /// Generated input fed to both solution and brute-force binaries.
    input: String,
    /// Reference output produced by the brute-force binary.
    expected: String,
    /// Standard output captured from the candidate solution.
    actual: String,
}

/// Per-worker temporary scratch file paths cleaned up automatically on drop.
struct WorkerScratch {
    /// Temporary directory housing this worker's scratch files.
    dir: PathBuf,
    /// Empty stdin file passed to the generator process.
    empty_stdin: PathBuf,
    /// File storing the generated input for the active seed.
    generated_input: PathBuf,
    /// Temporary file storing candidate output for custom checker verification.
    checker_actual: PathBuf,
    /// Temporary file storing expected output for custom checker verification.
    checker_expected: PathBuf,
}

impl WorkerScratch {
    /// Allocates a unique scratch directory and creates an empty stdin file for a worker thread.
    fn new(worker_id: usize) -> Result<Self> {
        let pid = std::process::id();
        let base_dir = std::env::temp_dir();
        loop {
            let seq = NEXT_SCRATCH_ID.fetch_add(1, Ordering::Relaxed);
            let dir = base_dir.join(format!("argonaut_stress_{pid}_{worker_id}_{seq}"));
            if dir.exists() {
                continue;
            }
            fs::create_dir_all(&dir).with_context(|| {
                format!(
                    "Failed to create stress scratch directory: {}",
                    dir.display()
                )
            })?;

            let empty_stdin = dir.join("empty.txt");
            fs::write(&empty_stdin, "").with_context(|| {
                format!(
                    "Failed to create empty stdin scratch file: {}",
                    empty_stdin.display()
                )
            })?;

            return Ok(Self {
                generated_input: dir.join("input.txt"),
                checker_actual: dir.join("actual.txt"),
                checker_expected: dir.join("expected.txt"),
                empty_stdin,
                dir,
            });
        }
    }
}

impl Drop for WorkerScratch {
    /// Removes the worker's temporary scratch directory tree when dropped.
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Differential stress-testing service coordinating concurrent generator, brute, and solution runs.
pub struct StressTester;

impl StressTester {
    /// Compiles inputs as needed and runs `stress_config.cases` trials across worker threads.
    pub fn run_stress(
        stress_config: StressConfig,
        app_config: &Configuration,
    ) -> Result<StressOutcome> {
        let executables = Self::prepare_executables(&stress_config, app_config)?;
        if stress_config.cases == 0 {
            return Ok(StressOutcome::Passed { cases: 0 });
        }

        let worker_count = stress_config.jobs.max(1).min(stress_config.cases);
        let next_seed = AtomicUsize::new(0);
        let stop_flag = AtomicBool::new(false);
        let failure_slot: Mutex<Option<StressFailure>> = Mutex::new(None);
        let error_slot: Mutex<Option<anyhow::Error>> = Mutex::new(None);

        thread::scope(|scope| {
            for worker_id in 0..worker_count {
                let executables_ref = &executables;
                let config_ref = &stress_config;
                let next_seed_ref = &next_seed;
                let stop_flag_ref = &stop_flag;
                let failure_ref = &failure_slot;
                let error_ref = &error_slot;

                scope.spawn(move || {
                    Self::run_worker(
                        worker_id,
                        executables_ref,
                        config_ref,
                        next_seed_ref,
                        stop_flag_ref,
                        failure_ref,
                        error_ref,
                    );
                });
            }
        });

        let worker_error = match error_slot.into_inner() {
            Ok(err) => err,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(err) = worker_error {
            return Err(err);
        }

        let failure = match failure_slot.into_inner() {
            Ok(slot) => slot,
            Err(poisoned) => poisoned.into_inner(),
        };

        let failure = match failure {
            Some(f) => f,
            None => {
                return Ok(StressOutcome::Passed {
                    cases: stress_config.cases,
                });
            }
        };

        let saved_case_id = if stress_config.save {
            let stem = executables
                .solution
                .path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy();
            let tests_dir = ProjectLayout::from_binary(&executables.solution.path).tests_dir(&stem);
            Some(CaseManager::add_case_in_dir(
                &tests_dir,
                &failure.input,
                &failure.expected,
            )?)
        } else {
            None
        };

        Ok(StressOutcome::Failed {
            seed: failure.seed,
            verdict: failure.verdict,
            detail: failure.detail,
            input: failure.input,
            expected: failure.expected,
            actual: failure.actual,
            saved_case_id,
        })
    }

    /// Runs [`Self::run_stress`], renders terminal progress and diagnostics, and errors on failure.
    pub fn execute_stress(stress_config: StressConfig, app_config: &Configuration) -> Result<()> {
        Ui::section("Stress Testing");
        Ui::meta("solution", stress_config.solution.display());
        Ui::meta("brute", stress_config.brute.display());
        Ui::meta("generator", stress_config.generator.display());
        if let Some(ref checker) = stress_config.checker {
            Ui::meta("checker", checker.display());
        }
        Ui::meta("cases", stress_config.cases);
        Ui::meta("jobs", stress_config.jobs.max(1));

        match Self::run_stress(stress_config, app_config)? {
            StressOutcome::Passed { cases } => {
                println!();
                Ui::ok(format!("Passed {cases} / {cases} stress cases"));
                Ok(())
            }
            StressOutcome::Failed {
                seed,
                verdict,
                detail,
                input: _,
                expected,
                actual,
                saved_case_id,
            } => {
                println!();
                Ui::test_result(&format!("seed {seed}"), &verdict, 0.0, &detail);
                if !expected.is_empty() || !actual.is_empty() {
                    Ui::test_diff(&actual, &expected);
                }
                if let Some(case_id) = saved_case_id {
                    Ui::ok(format!("Saved counterexample as test case {case_id}"));
                }
                anyhow::bail!("Stress test failed on seed {seed} ({verdict})")
            }
        }
    }

    /// Compiles or validates the solution, brute, generator, and optional checker executables.
    fn prepare_executables(
        stress_config: &StressConfig,
        app_config: &Configuration,
    ) -> Result<PreparedExecutables> {
        let solution = Self::prepare_binary(&stress_config.solution, app_config)?;
        let brute = Self::prepare_binary(&stress_config.brute, app_config)?;
        let generator = Self::prepare_binary(&stress_config.generator, app_config)?;
        let checker = match stress_config.checker {
            Some(ref path) => Some(Self::prepare_binary(path, app_config)?),
            None => None,
        };

        Ok(PreparedExecutables {
            solution,
            brute,
            generator,
            checker,
        })
    }

    /// Prepares a single source or binary path and inspects it for sanitizer instrumentation.
    fn prepare_binary(path: &Path, app_config: &Configuration) -> Result<PreparedBinary> {
        let bin_path = Compiler::prepare_executable(path, app_config)?;
        let is_sanitizer = Runner::is_sanitizer_binary(&bin_path);
        Ok(PreparedBinary {
            path: bin_path,
            is_sanitizer,
        })
    }

    /// Executes stress seeds in a loop until all seeds finish or `stop_flag` is raised.
    fn run_worker(
        worker_id: usize,
        executables: &PreparedExecutables,
        stress_config: &StressConfig,
        next_seed: &AtomicUsize,
        stop_flag: &AtomicBool,
        failure_slot: &Mutex<Option<StressFailure>>,
        error_slot: &Mutex<Option<anyhow::Error>>,
    ) {
        let scratch = match WorkerScratch::new(worker_id) {
            Ok(s) => s,
            Err(err) => {
                Self::record_error(error_slot, stop_flag, err);
                return;
            }
        };

        loop {
            if stop_flag.load(Ordering::Acquire) {
                break;
            }
            let idx = next_seed.fetch_add(1, Ordering::Relaxed);
            if idx >= stress_config.cases {
                break;
            }
            let seed = idx + 1;

            match Self::run_single_seed(seed, executables, stress_config, &scratch) {
                Ok(Some(failure)) => {
                    Self::record_failure(failure_slot, stop_flag, failure);
                    break;
                }
                Ok(None) => {}
                Err(err) => {
                    Self::record_error(error_slot, stop_flag, err);
                    break;
                }
            }
        }
    }

    /// Generates input for `seed`, executes brute and solution binaries, and evaluates correctness.
    fn run_single_seed(
        seed: usize,
        executables: &PreparedExecutables,
        stress_config: &StressConfig,
        scratch: &WorkerScratch,
    ) -> Result<Option<StressFailure>> {
        let gen_flags = Self::build_flags(&executables.generator, Some(AUXILIARY_TIMEOUT_MS), None);
        let gen_args = [seed.to_string()];
        let gen_res = Runner::execute_captured_with_args(
            &executables.generator.path,
            &gen_args,
            &scratch.empty_stdin,
            gen_flags,
        )?;
        if gen_res.timed_out {
            anyhow::bail!("Generator timed out on seed {seed}");
        }
        if !gen_res.status.success() {
            anyhow::bail!(
                "Generator failed on seed {seed} ({}): {}",
                gen_res.status,
                gen_res.stderr.trim()
            );
        }

        fs::write(&scratch.generated_input, &gen_res.stdout).with_context(|| {
            format!(
                "Failed to write generated input for seed {seed} to {}",
                scratch.generated_input.display()
            )
        })?;

        let brute_timeout = stress_config
            .time_limit_ms
            .unwrap_or(AUXILIARY_TIMEOUT_MS)
            .max(AUXILIARY_TIMEOUT_MS);
        let brute_flags = Self::build_flags(&executables.brute, Some(brute_timeout), None);
        let brute_res = Runner::execute_captured(
            &executables.brute.path,
            &scratch.generated_input,
            brute_flags,
        )?;
        if brute_res.timed_out {
            anyhow::bail!("Brute-force reference timed out on seed {seed}");
        }
        if !brute_res.status.success() {
            anyhow::bail!(
                "Brute-force reference failed on seed {seed} ({}): {}",
                brute_res.status,
                brute_res.stderr.trim()
            );
        }

        let sol_flags = Self::build_flags(
            &executables.solution,
            stress_config.time_limit_ms,
            stress_config.memory_limit_mb,
        );
        let sol_res = Runner::execute_captured(
            &executables.solution.path,
            &scratch.generated_input,
            sol_flags,
        )?;

        if let Some(failure) = Self::classify_solution_failure(
            seed,
            &sol_res,
            &gen_res.stdout,
            &brute_res.stdout,
            stress_config.memory_limit_mb,
        ) {
            return Ok(Some(failure));
        }

        Self::compare_outputs(
            seed,
            executables,
            stress_config,
            scratch,
            &gen_res.stdout,
            &brute_res.stdout,
            &sol_res.stdout,
        )
    }

    /// Checks whether `sol_res` failed with `TLE`, `MLE`, or `RTE`.
    fn classify_solution_failure(
        seed: usize,
        sol_res: &ExecutionResult,
        input: &str,
        expected: &str,
        memory_limit_mb: Option<usize>,
    ) -> Option<StressFailure> {
        let time_ms = sol_res.time_nanos as f64 / 1_000_000.0;
        if sol_res.timed_out {
            return Some(StressFailure {
                seed,
                verdict: "TLE".to_string(),
                detail: format!("Time Limit Exceeded ({time_ms:.2} ms)"),
                input: input.to_string(),
                expected: expected.to_string(),
                actual: sol_res.stdout.clone(),
            });
        }

        if Tester::is_memory_limit_exceeded(sol_res, memory_limit_mb) {
            return Some(StressFailure {
                seed,
                verdict: "MLE".to_string(),
                detail: format!("Memory Limit Exceeded ({} KB)", sol_res.peak_memory_kb),
                input: input.to_string(),
                expected: expected.to_string(),
                actual: sol_res.stdout.clone(),
            });
        }

        if !sol_res.status.success() {
            let trimmed_stderr = sol_res.stderr.trim();
            let detail = if trimmed_stderr.is_empty() {
                format!("Runtime Error ({})", sol_res.status)
            } else {
                format!("Runtime Error ({}): {trimmed_stderr}", sol_res.status)
            };
            return Some(StressFailure {
                seed,
                verdict: "RTE".to_string(),
                detail,
                input: input.to_string(),
                expected: expected.to_string(),
                actual: sol_res.stdout.clone(),
            });
        }

        None
    }

    /// Compares solution output against expected output using a custom checker or token comparator.
    fn compare_outputs(
        seed: usize,
        executables: &PreparedExecutables,
        stress_config: &StressConfig,
        scratch: &WorkerScratch,
        input: &str,
        expected: &str,
        actual: &str,
    ) -> Result<Option<StressFailure>> {
        let checker = match executables.checker {
            Some(ref chk) => chk,
            None => {
                let options = TestOptions {
                    eps: stress_config.eps,
                    ignore_case: stress_config.ignore_case,
                    ..TestOptions::default()
                };
                if Tester::validate_output_with_options(actual, expected, &options) {
                    return Ok(None);
                }
                return Ok(Some(StressFailure {
                    seed,
                    verdict: "WA".to_string(),
                    detail: "Output mismatch against brute-force reference".to_string(),
                    input: input.to_string(),
                    expected: expected.to_string(),
                    actual: actual.to_string(),
                }));
            }
        };

        fs::write(&scratch.checker_actual, actual).with_context(|| {
            format!(
                "Failed to write checker actual output to {}",
                scratch.checker_actual.display()
            )
        })?;
        fs::write(&scratch.checker_expected, expected).with_context(|| {
            format!(
                "Failed to write checker expected output to {}",
                scratch.checker_expected.display()
            )
        })?;

        let checker_args = [
            scratch.generated_input.to_string_lossy().into_owned(),
            scratch.checker_actual.to_string_lossy().into_owned(),
            scratch.checker_expected.to_string_lossy().into_owned(),
        ];
        let checker_flags = Self::build_flags(checker, Some(AUXILIARY_TIMEOUT_MS), None);
        let checker_res = Runner::execute_captured_with_args(
            &checker.path,
            &checker_args,
            &scratch.generated_input,
            checker_flags,
        )?;

        if !checker_res.timed_out && checker_res.status.success() {
            return Ok(None);
        }

        let trimmed_stderr = checker_res.stderr.trim();
        let detail = if checker_res.timed_out {
            "Checker Timed Out".to_string()
        } else if trimmed_stderr.is_empty() {
            "Wrong Answer".to_string()
        } else {
            trimmed_stderr.to_string()
        };

        Ok(Some(StressFailure {
            seed,
            verdict: "WA".to_string(),
            detail,
            input: input.to_string(),
            expected: expected.to_string(),
            actual: actual.to_string(),
        }))
    }

    /// Stores `failure` if no lower failing seed has been recorded yet and signals workers to stop.
    fn record_failure(
        failure_slot: &Mutex<Option<StressFailure>>,
        stop_flag: &AtomicBool,
        failure: StressFailure,
    ) {
        let mut guard = match failure_slot.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let should_replace = match guard.as_ref() {
            Some(existing) => failure.seed < existing.seed,
            None => true,
        };
        if should_replace {
            *guard = Some(failure);
        }
        stop_flag.store(true, Ordering::Release);
    }

    /// Stores the first fatal worker error and signals all workers to stop.
    fn record_error(
        error_slot: &Mutex<Option<anyhow::Error>>,
        stop_flag: &AtomicBool,
        error: anyhow::Error,
    ) {
        let mut guard = match error_slot.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if guard.is_none() {
            *guard = Some(error);
        }
        stop_flag.store(true, Ordering::Release);
    }

    /// Builds `RunnerFlags` tuned for `binary` sanitizer support and optional resource limits.
    fn build_flags(
        binary: &PreparedBinary,
        time_limit_ms: Option<u64>,
        memory_limit_mb: Option<usize>,
    ) -> RunnerFlags {
        RunnerFlags {
            time_limit_ms,
            memory_limit_mb,
            allow_threads: binary.is_sanitizer,
            skip_rlimit_as: binary.is_sanitizer,
            quiet_meta: true,
            ..RunnerFlags::default()
        }
    }
}
