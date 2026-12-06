use crate::config::settings::Configuration;
use crate::core::compiler::{BuildArguments, Compiler};
use crate::core::runner::{ExecutionResult, Runner, RunnerFlags};
use crate::parser::payload::TestCase;
use crate::utils::paths::{PathUtilities, ProjectLayout};
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use colored::Colorize;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Monotonic counter ensuring unique temporary output file names across concurrent checker runs.
static NEXT_TEMP_OUTPUT_ID: AtomicU64 = AtomicU64::new(0);

/// Options customizing test validation, case filtering, custom checkers, and stale binary rebuilds.
#[derive(Debug, Clone, Default)]
pub struct TestOptions {
    /// Optional absolute/relative floating-point tolerance for numeric token comparisons.
    pub eps: Option<f64>,
    /// Whether non-numeric token comparisons ignore ASCII case differences.
    pub ignore_case: bool,
    /// Optional path to a custom checker source (`.cpp`) or executable binary.
    pub checker: Option<PathBuf>,
    /// Optional case ID filter restricting suite execution to a single test case.
    pub case_filter: Option<String>,
    /// Whether stale compiled binaries should be rebuilt automatically before running tests.
    pub rebuild: bool,
}

/// Summary counts returned after running a test suite.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SuiteSummary {
    /// Number of executed test cases that received an `AC` verdict.
    pub passed: usize,
    /// Total number of test cases executed in the suite run.
    pub total: usize,
}

/// Compiled or prebuilt custom checker binary metadata for suite evaluation.
#[derive(Debug, Clone)]
struct PreparedChecker {
    /// Path to the executable checker binary.
    binary: PathBuf,
    /// Whether the checker binary was compiled with ASan/UBSan instrumentation.
    is_sanitizer: bool,
}

/// RAII guard for a temporary file storing solution stdout for custom checker verification.
struct TempOutputFile {
    /// Filesystem path of the temporary output file removed on drop.
    path: PathBuf,
}

impl TempOutputFile {
    /// Creates a unique file in `std::env::temp_dir()` containing `contents`.
    fn create(contents: &str) -> Result<Self> {
        let pid = std::process::id();
        let base_dir = std::env::temp_dir();
        loop {
            let seq = NEXT_TEMP_OUTPUT_ID.fetch_add(1, Ordering::Relaxed);
            let path = base_dir.join(format!("argonaut_checker_actual_{pid}_{seq}.txt"));
            let open_res = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path);
            let mut file = match open_res {
                Ok(file) => file,
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(err).with_context(|| {
                        format!(
                            "Failed to create temporary checker output file: {}",
                            path.display()
                        )
                    });
                }
            };
            file.write_all(contents.as_bytes()).with_context(|| {
                format!(
                    "Failed to write temporary checker output file: {}",
                    path.display()
                )
            })?;
            return Ok(Self { path });
        }
    }
}

impl Drop for TempOutputFile {
    /// Removes the temporary checker output file when the guard leaves scope.
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Time and memory constraints extracted from problem header comments in a source file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ProblemLimits {
    /// Maximum allowed runtime per test case in milliseconds.
    time_limit_ms: Option<u64>,
    /// Maximum allowed memory per test case in megabytes.
    memory_limit_mb: Option<usize>,
}

/// Executes compiled solutions against sample and custom test suites.
pub struct Tester;

impl Tester {
    /// Resolves the test target binary, warns if stale, and runs its suite or interactive fallback.
    pub fn execute_test(target: Option<&str>, force_input: bool, no_input: bool) -> Result<()> {
        Self::execute_test_with_options(
            target,
            force_input,
            no_input,
            TestOptions::default(),
            &Configuration::default(),
        )
    }

    /// Resolves the test target binary, handles stale rebuilds, and runs the suite with `options`.
    pub fn execute_test_with_options(
        target: Option<&str>,
        force_input: bool,
        no_input: bool,
        options: TestOptions,
        config: &Configuration,
    ) -> Result<()> {
        let (mut binary, display) = Compiler::resolve_test_target(target)?;
        Ui::section("Running Tests");
        Ui::meta("target", display);
        if let Some(source_path) = Compiler::is_binary_stale(&binary) {
            if options.rebuild {
                binary = Self::rebuild_stale_binary(&binary, &source_path, config)?;
                Ui::ok("rebuilt stale binary");
            } else {
                Ui::warn(format!(
                    "Source {} is newer than binary {}; rebuild before trusting results.",
                    source_path.display(),
                    binary.display()
                ));
            }
        }
        let summary = Self::run_suite_report(&binary, &options)?;
        if summary.total > 0 {
            return Ok(());
        }
        let use_file = Runner::resolve_input(&binary, force_input, no_input)?;
        Runner::run(&binary, use_file)
    }

    /// Rebuilds a stale `binary` from `source_path` preserving recorded metadata or falling back to `config`.
    fn rebuild_stale_binary(
        binary: &Path,
        source_path: &Path,
        config: &Configuration,
    ) -> Result<PathBuf> {
        let args = match Compiler::read_build_meta(binary) {
            Some(meta) => BuildArguments::new()
                .file(source_path)
                .includes(&meta.include_dirs)
                .cmd(meta.compiler)
                .std(meta.std_version)
                .mode(meta.mode)
                .debug(meta.debug)
                .log(config.build.log_file),
            None => {
                let include_dirs = PathUtilities::get_include_dirs(&[], config, source_path);
                BuildArguments::new()
                    .file(source_path)
                    .includes(&include_dirs)
                    .cmd(config.build.compiler.clone())
                    .std(config.build.std)
                    .log(config.build.log_file)
            }
        };
        Compiler::build(args)
    }

    /// Saves sample test cases for `problem_name` relative to `.`, removing any pre-existing
    /// `in_*.txt` and `out_*.txt` files first.
    pub fn save_tests(problem_name: &str, tests: &[TestCase]) -> Result<()> {
        Self::save_tests_in_dir(Path::new("."), problem_name, tests)
    }

    /// Saves sample test cases for `problem_name` into `<base_dir>/<problem_name>/.argo/tests/<problem_name>/`,
    /// removing any pre-existing `in_*.txt` and `out_*.txt` files first.
    pub fn save_tests_in_dir(
        base_dir: &Path,
        problem_name: &str,
        tests: &[TestCase],
    ) -> Result<()> {
        let layout = ProjectLayout::new(base_dir.join(problem_name));
        let test_directory = layout.tests_dir(problem_name);

        let closure = || {
            format!(
                "Failed to create test directory layout: {}",
                test_directory.display()
            )
        };
        fs::create_dir_all(&test_directory).with_context(closure)?;

        Self::clear_test_files(&test_directory)?;

        for (index, test) in tests.iter().enumerate() {
            let input = test_directory.join(format!("in_{}.txt", index + 1));
            let output = test_directory.join(format!("out_{}.txt", index + 1));

            let closure = || format!("Failed to write input payload: {}", input.display());
            fs::write(&input, &test.input).with_context(closure)?;

            let closure = || format!("Failed to write output payload: {}", output.display());
            fs::write(&output, &test.output).with_context(closure)?;
        }

        Ok(())
    }

    /// Removes pre-existing `in_*.txt` and `out_*.txt` files from `test_directory`.
    fn clear_test_files(test_directory: &Path) -> Result<()> {
        let entries = fs::read_dir(test_directory).with_context(|| {
            format!(
                "Failed to read test directory: {}",
                test_directory.display()
            )
        })?;

        for entry in entries {
            let entry = entry.with_context(|| {
                format!(
                    "Failed to inspect entry in test directory: {}",
                    test_directory.display()
                )
            })?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            let is_test_file = (name_str.starts_with("in_") || name_str.starts_with("out_"))
                && name_str.ends_with(".txt");
            if is_test_file {
                fs::remove_file(&path).with_context(|| {
                    format!("Failed to remove stale test file: {}", path.display())
                })?;
            }
        }

        Ok(())
    }

    /// Discovers and executes numbered `in_<id>.txt`/`out_<id>.txt` test pairs for `binary`.
    pub fn run_suite(binary: &Path) -> Result<usize> {
        Self::run_suite_with_options(binary, &TestOptions::default())
    }

    /// Discovers and executes test cases for `binary` using `options`, returning total cases run.
    pub fn run_suite_with_options(binary: &Path, options: &TestOptions) -> Result<usize> {
        let summary = Self::run_suite_report(binary, options)?;
        Ok(summary.total)
    }

    /// Discovers and executes test cases for `binary` using `options`, returning pass and total counts.
    pub fn run_suite_report(binary: &Path, options: &TestOptions) -> Result<SuiteSummary> {
        let stem = binary.file_stem().unwrap_or_default().to_string_lossy();
        let layout = ProjectLayout::from_binary(binary);
        let test_directory = layout.tests_dir(&stem);

        let mut test_cases = Self::discover_test_cases(&test_directory);
        if let Some(ref requested_id) = options.case_filter {
            let trimmed = requested_id.trim();
            test_cases.retain(|(id, _, _)| id == trimmed);
            if test_cases.is_empty() {
                anyhow::bail!(
                    "Requested test case '{}' was not found in {}",
                    trimmed,
                    test_directory.display()
                );
            }
        }

        if test_cases.is_empty() {
            return Ok(SuiteSummary::default());
        }

        let prepared_checker = match options.checker {
            Some(ref checker_path) => {
                let checker_bin = Self::prepare_checker(checker_path)?;
                let is_sanitizer = Runner::is_sanitizer_binary(&checker_bin);
                Some(PreparedChecker {
                    binary: checker_bin,
                    is_sanitizer,
                })
            }
            None => None,
        };

        let limits = Self::parse_problem_limits(binary);
        let is_san = Runner::is_sanitizer_binary(binary);
        let flags = RunnerFlags {
            time_limit_ms: limits.time_limit_ms,
            memory_limit_mb: limits.memory_limit_mb,
            allow_threads: is_san,
            skip_rlimit_as: is_san,
            quiet_meta: true,
            ..RunnerFlags::default()
        };

        println!();
        let mut passed = 0;
        let total = test_cases.len();

        for (id, in_file, out_file) in &test_cases {
            let expected = if prepared_checker.is_none() {
                fs::read_to_string(out_file)?
            } else {
                String::new()
            };

            match Runner::execute_captured(binary, in_file, flags) {
                Ok(result) => {
                    let accepted = Self::evaluate_case(
                        binary,
                        in_file,
                        out_file,
                        id,
                        &result,
                        &expected,
                        limits,
                        flags,
                        options,
                        prepared_checker.as_ref(),
                    );
                    if accepted {
                        passed += 1;
                    }
                }
                Err(error) => {
                    Ui::test_result_with_mem(id, "ERR", 0.0, None, "Execution Failed");
                    println!("  {}", error.to_string().red());
                }
            }
        }

        Ui::test_summary(passed, total);
        Ok(SuiteSummary { passed, total })
    }

    /// Scans `test_directory` for paired `in_<id>.txt` and `out_<id>.txt` files sorted numerically.
    fn discover_test_cases(test_directory: &Path) -> Vec<(String, PathBuf, PathBuf)> {
        if !test_directory.exists() || !test_directory.is_dir() {
            return Vec::new();
        }

        let mut test_cases = Vec::new();
        if let Ok(entries) = fs::read_dir(test_directory) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let id = match name
                    .strip_prefix("in_")
                    .and_then(|s| s.strip_suffix(".txt"))
                {
                    Some(id) if !id.is_empty() => id.to_string(),
                    _ => continue,
                };
                let output_file = test_directory.join(format!("out_{}.txt", id));
                if output_file.exists() {
                    test_cases.push((id, entry.path(), output_file));
                }
            }
        }

        test_cases.sort_by_key(|(id, _, _)| match id.parse::<u32>() {
            Ok(numeric) => (false, numeric, String::new()),
            Err(_) => (true, u32::MAX, id.clone()),
        });
        test_cases
    }

    /// Compiles a `.cpp` custom checker or validates an existing checker executable path.
    fn prepare_checker(checker_path: &Path) -> Result<PathBuf> {
        let is_cpp = checker_path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cpp"));
        if is_cpp {
            return Compiler::build(BuildArguments::new().file(checker_path).cmd("g++").std(20));
        }

        if !checker_path.is_file() {
            anyhow::bail!(
                "Custom checker does not exist or is not a file: {}",
                checker_path.display()
            );
        }
        Ok(checker_path.to_path_buf())
    }

    /// Classifies a single test execution result, renders its UI row, and returns `true` for `AC`.
    #[allow(clippy::too_many_arguments)]
    fn evaluate_case(
        binary: &Path,
        in_file: &Path,
        out_file: &Path,
        id: &str,
        result: &ExecutionResult,
        expected: &str,
        limits: ProblemLimits,
        flags: RunnerFlags,
        options: &TestOptions,
        checker: Option<&PreparedChecker>,
    ) -> bool {
        let time_ms = result.time_nanos as f64 / 1_000_000.0;
        let peak_kb = (result.peak_memory_kb > 0).then_some(result.peak_memory_kb);

        if result.timed_out {
            Ui::test_result_with_mem(id, "TLE", time_ms, peak_kb, "Time Limit Exceeded");
            return false;
        }

        if Self::is_memory_limit_exceeded(result, limits.memory_limit_mb) {
            Ui::test_result_with_mem(id, "MLE", time_ms, peak_kb, "Memory Limit Exceeded");
            return false;
        }

        if !result.status.success() {
            Ui::test_result_with_mem(id, "RTE", time_ms, peak_kb, "Runtime Error");
            if !result.stderr.is_empty() {
                println!("{}", result.stderr.trim().dimmed());
            }
            if Self::is_crash_signal(result.signal) {
                Runner::print_trace_for_input(binary, Some(in_file), flags.bt_limit);
            }
            return false;
        }

        if let Some(prepared) = checker {
            return Self::evaluate_with_checker(
                prepared,
                in_file,
                out_file,
                id,
                &result.stdout,
                time_ms,
                peak_kb,
            );
        }

        if Self::validate_output_with_options(&result.stdout, expected, options) {
            Ui::test_result_with_mem(id, "AC", time_ms, peak_kb, "Accepted");
            return true;
        }

        Ui::test_result_with_mem(id, "WA", time_ms, peak_kb, "Wrong Answer");
        Ui::test_diff(&result.stdout, expected);
        false
    }

    /// Runs a prepared custom checker binary with `<in> <actual> <expected>` arguments and renders the verdict.
    fn evaluate_with_checker(
        checker: &PreparedChecker,
        in_file: &Path,
        out_file: &Path,
        id: &str,
        actual_stdout: &str,
        time_ms: f64,
        peak_kb: Option<u64>,
    ) -> bool {
        let temp_actual = match TempOutputFile::create(actual_stdout) {
            Ok(file) => file,
            Err(error) => {
                Ui::test_result_with_mem(id, "ERR", time_ms, peak_kb, "Checker Setup Failed");
                println!("  {}", error.to_string().red());
                return false;
            }
        };

        let args = vec![
            in_file.to_string_lossy().into_owned(),
            temp_actual.path.to_string_lossy().into_owned(),
            out_file.to_string_lossy().into_owned(),
        ];
        let checker_flags = RunnerFlags {
            quiet_meta: true,
            time_limit_ms: Some(10_000),
            allow_threads: checker.is_sanitizer,
            skip_rlimit_as: checker.is_sanitizer,
            ..RunnerFlags::default()
        };

        let checker_result = match Runner::execute_captured_with_args(
            &checker.binary,
            &args,
            in_file,
            checker_flags,
        ) {
            Ok(res) => res,
            Err(error) => {
                Ui::test_result_with_mem(id, "ERR", time_ms, peak_kb, "Checker Execution Failed");
                println!("  {}", error.to_string().red());
                return false;
            }
        };

        if !checker_result.timed_out && checker_result.status.success() {
            Ui::test_result_with_mem(id, "AC", time_ms, peak_kb, "Accepted");
            return true;
        }

        let desc = if checker_result.timed_out {
            "Checker Timed Out"
        } else {
            "Wrong Answer"
        };
        Ui::test_result_with_mem(id, "WA", time_ms, peak_kb, desc);
        let trimmed_stderr = checker_result.stderr.trim();
        if !trimmed_stderr.is_empty() {
            println!("{}", trimmed_stderr.dimmed());
        }
        false
    }

    /// Returns `true` when peak RSS exceeds `memory_limit_mb` or an aborted run threw `std::bad_alloc`.
    pub(crate) fn is_memory_limit_exceeded(
        result: &ExecutionResult,
        memory_limit_mb: Option<usize>,
    ) -> bool {
        let limit_mb = match memory_limit_mb {
            Some(mb) => mb,
            None => return false,
        };

        result.peak_memory_kb > (limit_mb as u64) * 1024
            || (!result.status.success() && result.stderr.contains("std::bad_alloc"))
    }

    /// Returns `true` when `signal` is a fatal crash signal eligible for automated GDB tracing.
    fn is_crash_signal(signal: Option<i32>) -> bool {
        #[cfg(unix)]
        {
            matches!(
                signal,
                Some(libc::SIGSEGV | libc::SIGABRT | libc::SIGFPE | libc::SIGBUS | libc::SIGILL)
            )
        }
        #[cfg(not(unix))]
        {
            let _ = signal;
            false
        }
    }

    /// Compares `actual` and `expected` outputs token-by-token honoring `options.eps` and `options.ignore_case`.
    pub fn validate_output_with_options(
        actual: &str,
        expected: &str,
        options: &TestOptions,
    ) -> bool {
        let mut actual_tokens = actual.split_whitespace();
        let mut expected_tokens = expected.split_whitespace();

        loop {
            match (actual_tokens.next(), expected_tokens.next()) {
                (None, None) => return true,
                (Some(act), Some(exp)) => {
                    if !Self::tokens_match(act, exp, options) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
    }

    /// Evaluates whether a single pair of output tokens matches under `options`.
    fn tokens_match(actual: &str, expected: &str, options: &TestOptions) -> bool {
        match options.eps {
            Some(tol) => match (actual.parse::<f64>(), expected.parse::<f64>()) {
                (Ok(a), Ok(b)) if a.is_finite() && b.is_finite() => {
                    (a - b).abs() <= tol * 1.0_f64.max(b.abs())
                }
                _ => Self::compare_string_tokens(actual, expected, options.ignore_case),
            },
            None => Self::compare_string_tokens(actual, expected, options.ignore_case),
        }
    }

    /// Compares two non-numeric output tokens using exact or ASCII case-insensitive equality.
    fn compare_string_tokens(actual: &str, expected: &str, ignore_case: bool) -> bool {
        if ignore_case {
            actual.eq_ignore_ascii_case(expected)
        } else {
            actual == expected
        }
    }

    /// Parses `Time Limit:` and `Memory Limit:` headers from the source file corresponding to `binary`.
    fn parse_problem_limits(binary: &Path) -> ProblemLimits {
        let stem = match binary.file_stem() {
            Some(s) => s.to_string_lossy(),
            None => return ProblemLimits::default(),
        };
        let source_file = match Compiler::read_build_meta(binary) {
            Some(meta) => meta.source_path,
            None => ProjectLayout::from_binary(binary).source_file(&stem),
        };

        if !source_file.exists() {
            return ProblemLimits::default();
        }

        let file = match File::open(source_file) {
            Ok(f) => f,
            Err(_) => return ProblemLimits::default(),
        };
        let reader = BufReader::new(file);
        let mut limits = ProblemLimits::default();

        for line in reader.lines().map_while(Result::ok) {
            if limits.time_limit_ms.is_none() {
                limits.time_limit_ms = Self::parse_header_limit(&line, "Time Limit:");
            }
            if limits.memory_limit_mb.is_none() {
                limits.memory_limit_mb = Self::parse_header_limit(&line, "Memory Limit:")
                    .and_then(|mb| usize::try_from(mb).ok());
            }
            if limits.time_limit_ms.is_some() && limits.memory_limit_mb.is_some() {
                break;
            }
        }

        limits
    }

    /// Extracts the leading unsigned integer immediately following `label` in a comment line.
    fn parse_header_limit(line: &str, label: &str) -> Option<u64> {
        let (_, limit_part) = line.split_once(label)?;
        let num_part: String = limit_part
            .chars()
            .skip_while(|c| c.is_whitespace())
            .take_while(|c| c.is_ascii_digit())
            .collect();
        num_part.parse::<u64>().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::path::PathBuf;
    use std::process::ExitStatus;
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
                "argonaut_tester_test_{label}_{}_{}",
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

    /// Verifies `parse_problem_limits` extracts both time and memory headers from the source file.
    #[test]
    fn parse_problem_limits_reads_time_and_memory() {
        let workspace = TempWorkspace::new("limits");
        let source = workspace.path.join("problem.cpp");
        fs::write(
            &source,
            "/**\n * Problem: A\n * Time Limit: 2500 ms\n * Memory Limit: 256 MB\n */\nint main() {}\n",
        )
        .expect("failed to write source");

        let binary = ProjectLayout::from_source_file(&source).binary("problem");
        let limits = Tester::parse_problem_limits(&binary);
        assert_eq!(
            limits,
            ProblemLimits {
                time_limit_ms: Some(2500),
                memory_limit_mb: Some(256),
            }
        );
    }

    /// Verifies `is_memory_limit_exceeded` detects RSS overruns and `std::bad_alloc` failures.
    #[test]
    fn memory_limit_classification_checks_rss_and_bad_alloc() {
        let rss_exceeded = ExecutionResult {
            status: ExitStatus::from_raw(0),
            stdout: String::new(),
            stderr: String::new(),
            time_nanos: 1_000_000,
            peak_memory_kb: 256 * 1024 + 1,
            timed_out: false,
            signal: None,
        };
        assert!(Tester::is_memory_limit_exceeded(&rss_exceeded, Some(256)));
        assert!(!Tester::is_memory_limit_exceeded(&rss_exceeded, None));

        let bad_alloc = ExecutionResult {
            status: ExitStatus::from_raw(1 << 8),
            stdout: String::new(),
            stderr: "terminate called after throwing an instance of 'std::bad_alloc'".into(),
            time_nanos: 1_000_000,
            peak_memory_kb: 1024,
            timed_out: false,
            signal: None,
        };
        assert!(Tester::is_memory_limit_exceeded(&bad_alloc, Some(256)));
    }
}
