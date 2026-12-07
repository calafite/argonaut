use crate::config::settings::Configuration;
use crate::core::compiler::{BuildArguments, Compiler};
use crate::core::runner::{ExecutionResult, Runner, RunnerFlags};
use crate::parser::payload::TestCase;
use crate::utils::paths::{PathUtilities, ProjectLayout};
use crate::utils::temp::TempFile;
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use colored::Colorize;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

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
        Self::test_with(
            target,
            force_input,
            no_input,
            TestOptions::default(),
            &Configuration::default(),
        )
    }

    /// Resolves the test target binary, handles stale rebuilds, and runs the suite with `options`.
    pub fn test_with(
        target: Option<&str>,
        force_input: bool,
        no_input: bool,
        options: TestOptions,
        config: &Configuration,
    ) -> Result<()> {
        let (mut binary, display) = Compiler::resolve_target(target)?;
        Ui::section("Running Tests");
        Ui::meta("target", display);

        if let Some(source_path) = Compiler::stale_source(&binary) {
            if options.rebuild {
                binary = Self::rebuild_binary(&binary, &source_path, config)?;
                Ui::ok("rebuilt stale binary");
            } else {
                Ui::warn(format!(
                    "Source {} is newer than binary {}; rebuild before trusting results.",
                    source_path.display(),
                    binary.display()
                ));
            }
        }

        let summary = Self::suite_report(&binary, &options)?;
        if summary.total > 0 {
            return Ok(());
        }

        let use_file = Runner::resolve_input(&binary, force_input, no_input)?;
        Runner::run(&binary, use_file)
    }

    /// Rebuilds a stale `binary` from `source_path` preserving recorded metadata or falling back to `config`.
    fn rebuild_binary(
        binary: &Path,
        source_path: &Path,
        config: &Configuration,
    ) -> Result<PathBuf> {
        let args = match Compiler::read_meta(binary) {
            Some(meta) => BuildArguments::new()
                .file(source_path)
                .includes(&meta.include_dirs)
                .cmd(meta.compiler)
                .std(meta.std_version)
                .mode(meta.mode)
                .debug(meta.debug)
                .log(config.build.log_file),
            None => {
                let include_dirs = PathUtilities::include_dirs(&[], config, source_path);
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
        Self::save_dir(Path::new("."), problem_name, tests)
    }

    /// Saves sample test cases for `problem_name` into `<base_dir>/<problem_name>/.argo/tests/<problem_name>/`,
    /// removing any pre-existing `in_*.txt` and `out_*.txt` files first.
    pub fn save_dir(base_dir: &Path, problem_name: &str, tests: &[TestCase]) -> Result<()> {
        let layout = ProjectLayout::new(base_dir.join(problem_name));
        let test_dir = layout.tests_dir(problem_name);

        let dir_err = || {
            format!(
                "Failed to create test directory layout: {}",
                test_dir.display()
            )
        };
        fs::create_dir_all(&test_dir).with_context(dir_err)?;

        Self::clear_tests(&test_dir)?;

        for (index, test) in tests.iter().enumerate() {
            let input = test_dir.join(format!("in_{}.txt", index + 1));
            let output = test_dir.join(format!("out_{}.txt", index + 1));

            let in_err = || format!("Failed to write input payload: {}", input.display());
            fs::write(&input, &test.input).with_context(in_err)?;

            let out_err = || format!("Failed to write output payload: {}", output.display());
            fs::write(&output, &test.output).with_context(out_err)?;
        }

        Ok(())
    }

    /// Removes pre-existing `in_*.txt` and `out_*.txt` files from `test_dir`.
    fn clear_tests(test_dir: &Path) -> Result<()> {
        let read_err = || format!("Failed to read test directory: {}", test_dir.display());
        let entries = fs::read_dir(test_dir).with_context(read_err)?;

        for entry in entries {
            let entry_err = || {
                format!(
                    "Failed to inspect entry in test directory: {}",
                    test_dir.display()
                )
            };
            let entry = entry.with_context(entry_err)?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }

            let name = entry.file_name();
            let name_text = name.to_string_lossy();
            let is_input = name_text.starts_with("in_");
            let is_output = name_text.starts_with("out_");
            let is_test = (is_input || is_output) && name_text.ends_with(".txt");

            if is_test {
                let remove_err = || format!("Failed to remove stale test file: {}", path.display());
                fs::remove_file(&path).with_context(remove_err)?;
            }
        }

        Ok(())
    }

    /// Discovers and executes numbered `in_<id>.txt`/`out_<id>.txt` test pairs for `binary`.
    pub fn run_suite(binary: &Path) -> Result<usize> {
        Self::suite_with(binary, &TestOptions::default())
    }

    /// Discovers and executes test cases for `binary` using `options`, returning total cases run.
    pub fn suite_with(binary: &Path, options: &TestOptions) -> Result<usize> {
        let summary = Self::suite_report(binary, options)?;
        Ok(summary.total)
    }

    /// Discovers and executes test cases for `binary` using `options`, returning pass and total counts.
    pub fn suite_report(binary: &Path, options: &TestOptions) -> Result<SuiteSummary> {
        let stem = binary.file_stem().unwrap_or_default().to_string_lossy();
        let layout = ProjectLayout::from_binary(binary);
        let test_dir = layout.tests_dir(&stem);

        let mut test_cases = Self::discover_cases(&test_dir);
        if let Some(ref requested_id) = options.case_filter {
            let trimmed = requested_id.trim();
            test_cases.retain(|(id, _, _)| id == trimmed);
            if test_cases.is_empty() {
                anyhow::bail!(
                    "Requested test case '{}' was not found in {}",
                    trimmed,
                    test_dir.display()
                );
            }
        }

        if test_cases.is_empty() {
            return Ok(SuiteSummary::default());
        }

        let checker = match options.checker {
            Some(ref checker_path) => {
                let checker_bin = Self::prepare_checker(checker_path)?;
                let is_sanitizer = Runner::has_sanitizer(&checker_bin);
                Some(PreparedChecker {
                    binary: checker_bin,
                    is_sanitizer,
                })
            }
            None => None,
        };

        let limits = Self::parse_limits(binary);
        let is_san = Runner::has_sanitizer(binary);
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
            let expected = if checker.is_none() {
                fs::read_to_string(out_file)?
            } else {
                String::new()
            };

            match Runner::run_captured(binary, in_file, flags) {
                Ok(result) => {
                    let accepted = Self::eval_case(
                        binary,
                        in_file,
                        out_file,
                        id,
                        &result,
                        &expected,
                        limits,
                        flags,
                        options,
                        checker.as_ref(),
                    );
                    if accepted {
                        passed += 1;
                    }
                }
                Err(error) => {
                    Ui::test_metric(id, "ERR", 0.0, None, "Execution Failed");
                    println!("  {}", error.to_string().red());
                }
            }
        }

        Ui::test_summary(passed, total);
        Ok(SuiteSummary { passed, total })
    }

    /// Scans `test_dir` for paired `in_<id>.txt` and `out_<id>.txt` files sorted numerically.
    fn discover_cases(test_dir: &Path) -> Vec<(String, PathBuf, PathBuf)> {
        if !test_dir.exists() || !test_dir.is_dir() {
            return Vec::new();
        }

        let mut test_cases = Vec::new();
        if let Ok(entries) = fs::read_dir(test_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let id = match name
                    .strip_prefix("in_")
                    .and_then(|text| text.strip_suffix(".txt"))
                {
                    Some(id) if !id.is_empty() => id.to_string(),
                    _ => continue,
                };
                let out_file = test_dir.join(format!("out_{}.txt", id));
                if out_file.exists() {
                    test_cases.push((id, entry.path(), out_file));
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
            let args = BuildArguments::new().file(checker_path).cmd("g++").std(20);
            return Compiler::build(args);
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
    fn eval_case(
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
            Ui::test_metric(id, "TLE", time_ms, peak_kb, "Time Limit Exceeded");
            return false;
        }

        if Self::is_mle(result, limits.memory_limit_mb) {
            Ui::test_metric(id, "MLE", time_ms, peak_kb, "Memory Limit Exceeded");
            return false;
        }

        if !result.status.success() {
            Ui::test_metric(id, "RTE", time_ms, peak_kb, "Runtime Error");
            if !result.stderr.is_empty() {
                println!("{}", result.stderr.trim().dimmed());
            }
            if Self::is_crash(result.signal) {
                Runner::trace_input(binary, Some(in_file), flags.bt_limit);
            }
            return false;
        }

        if let Some(prepared) = checker {
            return Self::eval_checker(
                prepared,
                in_file,
                out_file,
                id,
                &result.stdout,
                time_ms,
                peak_kb,
            );
        }

        if Self::check_output(&result.stdout, expected, options) {
            Ui::test_metric(id, "AC", time_ms, peak_kb, "Accepted");
            return true;
        }

        Ui::test_metric(id, "WA", time_ms, peak_kb, "Wrong Answer");
        Ui::test_diff(&result.stdout, expected);
        false
    }

    /// Runs a prepared custom checker binary with `<in> <actual> <expected>` arguments and renders the verdict.
    fn eval_checker(
        checker: &PreparedChecker,
        in_file: &Path,
        out_file: &Path,
        id: &str,
        actual_out: &str,
        time_ms: f64,
        peak_kb: Option<u64>,
    ) -> bool {
        let temp_actual = match TempFile::create("checker", "txt", actual_out.as_bytes()) {
            Ok(file) => file,
            Err(error) => {
                Ui::test_metric(id, "ERR", time_ms, peak_kb, "Checker Setup Failed");
                println!("  {}", error.to_string().red());
                return false;
            }
        };

        let args = vec![
            in_file.to_string_lossy().into_owned(),
            temp_actual.path().to_string_lossy().into_owned(),
            out_file.to_string_lossy().into_owned(),
        ];
        let checker_flags = RunnerFlags {
            quiet_meta: true,
            time_limit_ms: Some(10_000),
            allow_threads: checker.is_sanitizer,
            skip_rlimit_as: checker.is_sanitizer,
            ..RunnerFlags::default()
        };

        let checker_res = match Runner::run_args(&checker.binary, &args, in_file, checker_flags) {
            Ok(res) => res,
            Err(error) => {
                Ui::test_metric(id, "ERR", time_ms, peak_kb, "Checker Execution Failed");
                println!("  {}", error.to_string().red());
                return false;
            }
        };

        if !checker_res.timed_out && checker_res.status.success() {
            Ui::test_metric(id, "AC", time_ms, peak_kb, "Accepted");
            return true;
        }

        let desc = if checker_res.timed_out {
            "Checker Timed Out"
        } else {
            "Wrong Answer"
        };
        Ui::test_metric(id, "WA", time_ms, peak_kb, desc);

        let trimmed_err = checker_res.stderr.trim();
        if !trimmed_err.is_empty() {
            println!("{}", trimmed_err.dimmed());
        }
        false
    }

    /// Returns `true` when peak RSS exceeds `memory_limit` or an aborted run threw `std::bad_alloc`.
    pub(crate) fn is_mle(result: &ExecutionResult, memory_limit: Option<usize>) -> bool {
        let limit_mb = match memory_limit {
            Some(megabytes) => megabytes,
            None => return false,
        };

        let rss_overrun = result.peak_memory_kb > (limit_mb as u64) * 1024;
        let bad_alloc = !result.status.success() && result.stderr.contains("std::bad_alloc");
        rss_overrun || bad_alloc
    }

    /// Returns `true` when `signal` is a fatal crash signal eligible for automated GDB tracing.
    fn is_crash(signal: Option<i32>) -> bool {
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
    pub fn check_output(actual: &str, expected: &str, options: &TestOptions) -> bool {
        let mut actual_iter = actual.split_whitespace();
        let mut expected_iter = expected.split_whitespace();

        loop {
            match (actual_iter.next(), expected_iter.next()) {
                (None, None) => return true,
                (Some(actual_tok), Some(expected_tok)) => {
                    if !Self::tokens_match(actual_tok, expected_tok, options) {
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
            Some(tolerance) => match (actual.parse::<f64>(), expected.parse::<f64>()) {
                (Ok(actual_num), Ok(expected_num))
                    if actual_num.is_finite() && expected_num.is_finite() =>
                {
                    let diff = (actual_num - expected_num).abs();
                    let scale = 1.0_f64.max(expected_num.abs());
                    diff <= tolerance * scale
                }
                _ => Self::compare_tokens(actual, expected, options.ignore_case),
            },
            None => Self::compare_tokens(actual, expected, options.ignore_case),
        }
    }

    /// Compares two non-numeric output tokens using exact or ASCII case-insensitive equality.
    fn compare_tokens(actual: &str, expected: &str, ignore_case: bool) -> bool {
        if ignore_case {
            actual.eq_ignore_ascii_case(expected)
        } else {
            actual == expected
        }
    }

    /// Parses `Time Limit:` and `Memory Limit:` headers from the source file corresponding to `binary`.
    fn parse_limits(binary: &Path) -> ProblemLimits {
        let stem = match binary.file_stem() {
            Some(raw_stem) => raw_stem.to_string_lossy(),
            None => return ProblemLimits::default(),
        };
        let source_file = match Compiler::read_meta(binary) {
            Some(meta) => meta.source_path,
            None => ProjectLayout::from_binary(binary).source_file(&stem),
        };

        if !source_file.exists() {
            return ProblemLimits::default();
        }

        let file = match File::open(source_file) {
            Ok(raw_file) => raw_file,
            Err(_) => return ProblemLimits::default(),
        };
        let reader = BufReader::new(file);
        let mut limits = ProblemLimits::default();

        for line in reader.lines().map_while(Result::ok) {
            if limits.time_limit_ms.is_none() {
                limits.time_limit_ms = Self::parse_header(&line, "Time Limit:");
            }
            if limits.memory_limit_mb.is_none() {
                limits.memory_limit_mb = Self::parse_header(&line, "Memory Limit:")
                    .and_then(|megabytes| usize::try_from(megabytes).ok());
            }
            if limits.time_limit_ms.is_some() && limits.memory_limit_mb.is_some() {
                break;
            }
        }

        limits
    }

    /// Extracts the leading unsigned integer immediately following `label` in a comment line.
    fn parse_header(line: &str, label: &str) -> Option<u64> {
        let (_, limit_part) = line.split_once(label)?;
        let num_part: String = limit_part
            .chars()
            .skip_while(|ch| ch.is_whitespace())
            .take_while(|ch| ch.is_ascii_digit())
            .collect();
        num_part.parse::<u64>().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::temp::TempDir;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    /// Verifies `parse_limits` extracts both time and memory headers from the source file.
    #[test]
    fn header_limits() {
        let workspace = TempDir::create("limits").expect("create temp dir");
        let source = workspace.path().join("problem.cpp");
        fs::write(
            &source,
            "/**\n * Problem: A\n * Time Limit: 2500 ms\n * Memory Limit: 256 MB\n */\nint main() {}\n",
        )
        .expect("write source");

        let binary = ProjectLayout::from_source(&source).binary("problem");
        let limits = Tester::parse_limits(&binary);
        assert_eq!(
            limits,
            ProblemLimits {
                time_limit_ms: Some(2500),
                memory_limit_mb: Some(256),
            }
        );
    }

    /// Verifies `is_mle` detects RSS overruns and `std::bad_alloc` failures.
    #[test]
    fn mle_classification() {
        let rss_exceeded = ExecutionResult {
            status: ExitStatus::from_raw(0),
            stdout: String::new(),
            stderr: String::new(),
            time_nanos: 1_000_000,
            peak_memory_kb: 256 * 1024 + 1,
            timed_out: false,
            signal: None,
        };
        assert!(Tester::is_mle(&rss_exceeded, Some(256)));
        assert!(!Tester::is_mle(&rss_exceeded, None));

        let bad_alloc = ExecutionResult {
            status: ExitStatus::from_raw(1 << 8),
            stdout: String::new(),
            stderr: "terminate called after throwing an instance of 'std::bad_alloc'".into(),
            time_nanos: 1_000_000,
            peak_memory_kb: 1024,
            timed_out: false,
            signal: None,
        };
        assert!(Tester::is_mle(&bad_alloc, Some(256)));
    }
}
