use crate::core::compiler::Compiler;
use crate::core::runner::{ExecutionResult, Runner, RunnerFlags};
use crate::parser::payload::TestCase;
use crate::utils::paths::ProjectLayout;
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use colored::Colorize;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::Path;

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
        let (binary, display) = Compiler::resolve_test_target(target)?;
        Ui::section("Running Tests");
        Ui::meta("target", display);
        if let Some(source_path) = Compiler::is_binary_stale(&binary) {
            Ui::warn(format!(
                "Source {} is newer than binary {}; rebuild before trusting results.",
                source_path.display(),
                binary.display()
            ));
        }
        let tests_run = Self::run_suite(&binary)?;
        if tests_run > 0 {
            return Ok(());
        }
        let use_file = Runner::resolve_input(&binary, force_input, no_input)?;
        Runner::run(&binary, use_file)
    }

    /// Saves sample test cases for `problem_name`, removing any pre-existing `in_*.txt` and `out_*.txt` files first.
    pub fn save_tests(problem_name: &str, tests: &[TestCase]) -> Result<()> {
        let layout = ProjectLayout::new(problem_name);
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
        let stem = binary.file_stem().unwrap_or_default().to_string_lossy();
        let layout = ProjectLayout::from_binary(binary);
        let test_directory = layout.tests_dir(&stem);

        if !test_directory.exists() || !test_directory.is_dir() {
            return Ok(0);
        }

        let mut test_cases = Vec::new();
        if let Ok(entries) = fs::read_dir(&test_directory) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with("in_") && name.ends_with(".txt") {
                    let id = name
                        .trim_start_matches("in_")
                        .trim_end_matches(".txt")
                        .to_string();
                    let output_file = test_directory.join(format!("out_{}.txt", id));
                    if output_file.exists() {
                        test_cases.push((id, entry.path(), output_file));
                    }
                }
            }
        }

        if test_cases.is_empty() {
            return Ok(0);
        }

        test_cases.sort_by_key(|(id, _, _)| id.parse::<u32>().unwrap_or(0));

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
            let expected = fs::read_to_string(out_file)?;

            match Runner::execute_captured(binary, in_file, flags) {
                Ok(result) => {
                    if Self::evaluate_case(binary, in_file, id, &result, &expected, limits, flags) {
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
        Ok(total)
    }

    /// Classifies a single test execution result, renders its UI row, and returns `true` for `AC`.
    fn evaluate_case(
        binary: &Path,
        in_file: &Path,
        id: &str,
        result: &ExecutionResult,
        expected: &str,
        limits: ProblemLimits,
        flags: RunnerFlags,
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

        if Self::validate_output(&result.stdout, expected) {
            Ui::test_result_with_mem(id, "AC", time_ms, peak_kb, "Accepted");
            return true;
        }

        Ui::test_result_with_mem(id, "WA", time_ms, peak_kb, "Wrong Answer");
        Ui::test_diff(&result.stdout, expected);
        false
    }

    /// Returns `true` when peak RSS exceeds `memory_limit_mb` or an aborted run threw `std::bad_alloc`.
    fn is_memory_limit_exceeded(result: &ExecutionResult, memory_limit_mb: Option<usize>) -> bool {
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

    /// Compares `actual` and `expected` outputs token-by-token, ignoring whitespace differences.
    fn validate_output(actual: &str, expected: &str) -> bool {
        let actual_tokens = actual.split_whitespace();
        let expected_tokens = expected.split_whitespace();
        actual_tokens.eq(expected_tokens)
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
