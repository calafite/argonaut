// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19

//! differential stress testing and result orchestration.

mod evaluation;

use crate::config::settings::Configuration;
use crate::core::cases::CaseManager;
use crate::core::compiler::Compiler;
use crate::core::runner::{Runner, RunnerFlags};
use crate::utils::paths::ProjectLayout;
use crate::utils::temp::TempDir;
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

/// default wall-clock safety timeout in milliseconds for generator, brute, and checker runs.
const AUX_TIMEOUT_MS: u64 = 10_000;

/// configuration parameters governing a differential stress-testing run.
#[derive(Debug, Clone)]
pub struct StressConfig {
    /// path to the candidate solution source (`.cpp`/`.s`/`.asm`) or compiled binary.
    pub solution: PathBuf,
    /// path to the brute-force reference source or compiled binary.
    pub brute: PathBuf,
    /// path to the test generator source or compiled binary receiving a 1-based seed argument.
    pub generator: PathBuf,
    /// optional path to a custom checker source or binary receiving `<in> <actual> <expected>`.
    pub checker: Option<PathBuf>,
    /// total number of generated seeds (`1..=cases`) to execute.
    pub cases: usize,
    /// maximum number of concurrent worker threads to spawn.
    pub jobs: usize,
    /// optional per-case wall-clock time limit in milliseconds enforced on the candidate solution.
    pub time_limit_ms: Option<u64>,
    /// optional memory limit in megabytes enforced on the candidate solution.
    pub memory_limit_mb: Option<usize>,
    /// optional floating-point comparison tolerance when no custom checker is configured.
    pub eps: Option<f64>,
    /// whether non-numeric token comparisons ignore ASCII case differences.
    pub ignore_case: bool,
    /// whether to persist the lowest failing seed's `(input, expected)` pair as a saved test case.
    pub save: bool,
}

/// result returned by [`StressTester::run_stress`] summarizing pass or counterexample status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StressOutcome {
    /// all generated stress cases matched the reference output within configured constraints.
    Passed {
        /// total number of stress cases executed.
        cases: usize,
    },
    /// at least one seed failed; reports the lowest failing seed and optional saved case ID.
    Failed {
        /// lowest 1-based seed that produced a failure.
        seed: usize,
        /// short verdict label (`WA`, `TLE`, `MLE`, or `RTE`).
        verdict: String,
        /// human-readable description of the failure cause.
        detail: String,
        /// generated input that triggered the failure.
        input: String,
        /// reference output produced by the brute-force binary.
        expected: String,
        /// standard output captured from the candidate solution.
        actual: String,
        /// numeric test case ID assigned when `save` is enabled, if saved.
        saved_case_id: Option<u32>,
    },
}

/// prepared executable path paired with sanitizer instrumentation metadata.
#[derive(Debug, Clone)]
struct PreparedBinary {
    /// filesystem path to the compiled or prebuilt executable.
    path: PathBuf,
    /// whether the binary is instrumented with ASan/UBSan.
    is_sanitizer: bool,
}

/// collection of all prepared executables required for a stress run.
#[derive(Debug, Clone)]
struct PreparedExecutables {
    /// prepared candidate solution binary.
    solution: PreparedBinary,
    /// prepared brute-force reference binary.
    brute: PreparedBinary,
    /// prepared deterministic generator binary.
    generator: PreparedBinary,
    /// optional prepared custom checker binary.
    checker: Option<PreparedBinary>,
}

/// counterexample details captured by a worker thread prior to optional fixture saving.
struct StressFailure {
    /// 1-based seed that triggered the failure.
    seed: usize,
    /// short verdict label (`WA`, `TLE`, `MLE`, or `RTE`).
    verdict: String,
    /// human-readable description of the failure cause.
    detail: String,
    /// generated input fed to both solution and brute-force binaries.
    input: String,
    /// reference output produced by the brute-force binary.
    expected: String,
    /// standard output captured from the candidate solution.
    actual: String,
}

/// per-worker temporary scratch file paths cleaned up automatically on drop.
struct WorkerScratch {
    /// RAII temporary directory housing this worker's scratch files.
    _temp: TempDir,
    /// empty stdin file passed to the generator process.
    empty_stdin: PathBuf,
    /// file storing the generated input for the active seed.
    gen_input: PathBuf,
    /// temporary file storing candidate output for custom checker verification.
    check_actual: PathBuf,
    /// temporary file storing expected output for custom checker verification.
    check_expected: PathBuf,
}

impl WorkerScratch {
    /// allocates a unique scratch directory and creates an empty stdin file for a worker thread.
    fn new() -> Result<Self> {
        let temp = TempDir::create("stress")?;
        let dir = temp.path();
        let empty_stdin = dir.join("empty.txt");
        let write_err = || {
            format!(
                "Failed to create empty stdin scratch file: {}",
                empty_stdin.display()
            )
        };
        fs::write(&empty_stdin, "").with_context(write_err)?;

        Ok(Self {
            gen_input: dir.join("input.txt"),
            check_actual: dir.join("actual.txt"),
            check_expected: dir.join("expected.txt"),
            empty_stdin,
            _temp: temp,
        })
    }
}

/// differential stress-testing service coordinating concurrent generator, brute, and solution runs.
pub struct StressTester;

impl StressTester {
    /// compiles inputs as needed and runs `stress_config.cases` trials across worker threads.
    pub fn run_stress(
        stress_config: StressConfig,
        app_config: &Configuration,
    ) -> Result<StressOutcome> {
        let executables = Self::prepare_all(&stress_config, app_config)?;
        if stress_config.cases == 0 {
            return Ok(StressOutcome::Passed { cases: 0 });
        }

        let worker_count = stress_config.jobs.max(1).min(stress_config.cases);
        let next_seed = AtomicUsize::new(0);
        let stop_flag = AtomicBool::new(false);
        let failure_slot: Mutex<Option<StressFailure>> = Mutex::new(None);
        let error_slot: Mutex<Option<anyhow::Error>> = Mutex::new(None);

        thread::scope(|scope| {
            for _ in 0..worker_count {
                let exec_ref = &executables;
                let config_ref = &stress_config;
                let seed_ref = &next_seed;
                let stop_ref = &stop_flag;
                let fail_ref = &failure_slot;
                let err_ref = &error_slot;

                scope.spawn(move || {
                    Self::run_worker(exec_ref, config_ref, seed_ref, stop_ref, fail_ref, err_ref);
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

        let failure_opt = match failure_slot.into_inner() {
            Ok(slot) => slot,
            Err(poisoned) => poisoned.into_inner(),
        };

        let failure = match failure_opt {
            Some(found) => found,
            None => {
                return Ok(StressOutcome::Passed {
                    cases: stress_config.cases,
                });
            }
        };

        let saved_id = if stress_config.save {
            let stem = executables
                .solution
                .path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy();
            let tests_dir = ProjectLayout::from_binary(&executables.solution.path).tests_dir(&stem);
            Some(CaseManager::add_case(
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
            saved_case_id: saved_id,
        })
    }

    /// runs [`Self::run_stress`], renders terminal progress and diagnostics, and errors on failure.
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
                saved_case_id: saved_id,
            } => {
                println!();
                Ui::test_result(&format!("seed {seed}"), &verdict, 0.0, &detail);
                if !expected.is_empty() || !actual.is_empty() {
                    Ui::test_diff(&actual, &expected);
                }
                if let Some(case_id) = saved_id {
                    Ui::ok(format!("Saved counterexample as test case {case_id}"));
                }
                anyhow::bail!("Stress test failed on seed {seed} ({verdict})")
            }
        }
    }

    /// compiles or validates the solution, brute, generator, and optional checker executables.
    fn prepare_all(
        stress_config: &StressConfig,
        app_config: &Configuration,
    ) -> Result<PreparedExecutables> {
        let solution = Self::prepare_bin(&stress_config.solution, app_config)?;
        let brute = Self::prepare_bin(&stress_config.brute, app_config)?;
        let generator = Self::prepare_bin(&stress_config.generator, app_config)?;
        let checker = match stress_config.checker {
            Some(ref path) => Some(Self::prepare_bin(path, app_config)?),
            None => None,
        };

        Ok(PreparedExecutables {
            solution,
            brute,
            generator,
            checker,
        })
    }

    /// prepares a single source or binary path and inspects it for sanitizer instrumentation.
    fn prepare_bin(path: &Path, app_config: &Configuration) -> Result<PreparedBinary> {
        let bin_path = Compiler::prepare_exec(path, app_config)?;
        let is_sanitizer = Runner::has_sanitizer(&bin_path);
        Ok(PreparedBinary {
            path: bin_path,
            is_sanitizer,
        })
    }

    /// executes stress seeds in a loop until all seeds finish or `stop_flag` is raised.
    fn run_worker(
        executables: &PreparedExecutables,
        stress_config: &StressConfig,
        next_seed: &AtomicUsize,
        stop_flag: &AtomicBool,
        failure_slot: &Mutex<Option<StressFailure>>,
        error_slot: &Mutex<Option<anyhow::Error>>,
    ) {
        let scratch = match WorkerScratch::new() {
            Ok(scratch) => scratch,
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

            match Self::run_seed(seed, executables, stress_config, &scratch) {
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

    /// generates input for `seed`, executes brute and solution binaries, and evaluates correctness.
    fn run_seed(
        seed: usize,
        executables: &PreparedExecutables,
        stress_config: &StressConfig,
        scratch: &WorkerScratch,
    ) -> Result<Option<StressFailure>> {
        let gen_flags = Self::build_flags(&executables.generator, Some(AUX_TIMEOUT_MS), None);
        let gen_args = [seed.to_string()];
        let gen_res = Runner::run_args(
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

        let write_err = || {
            format!(
                "Failed to write generated input for seed {seed} to {}",
                scratch.gen_input.display()
            )
        };
        fs::write(&scratch.gen_input, &gen_res.stdout).with_context(write_err)?;

        let brute_timeout = stress_config
            .time_limit_ms
            .unwrap_or(AUX_TIMEOUT_MS)
            .max(AUX_TIMEOUT_MS);
        let brute_flags = Self::build_flags(&executables.brute, Some(brute_timeout), None);
        let brute_res =
            Runner::run_captured(&executables.brute.path, &scratch.gen_input, brute_flags)?;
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
        let sol_res =
            Runner::run_captured(&executables.solution.path, &scratch.gen_input, sol_flags)?;

        if let Some(failure) = evaluation::check_solution(
            seed,
            &sol_res,
            &gen_res.stdout,
            &brute_res.stdout,
            stress_config.memory_limit_mb,
        ) {
            return Ok(Some(failure));
        }

        evaluation::compare_output(
            seed,
            executables,
            stress_config,
            scratch,
            &gen_res.stdout,
            &brute_res.stdout,
            &sol_res.stdout,
        )
    }

    /// stores `failure` if no lower failing seed has been recorded yet and signals workers to stop.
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

    /// stores the first fatal worker error and signals all workers to stop.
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

    /// builds `RunnerFlags` tuned for `binary` sanitizer support and optional resource limits.
    fn build_flags(
        binary: &PreparedBinary,
        time_ms: Option<u64>,
        mem_mb: Option<usize>,
    ) -> RunnerFlags {
        RunnerFlags {
            time_limit_ms: time_ms,
            memory_limit_mb: mem_mb,
            allow_threads: binary.is_sanitizer,
            skip_rlimit_as: binary.is_sanitizer,
            quiet_meta: true,
            ..RunnerFlags::default()
        }
    }
}
