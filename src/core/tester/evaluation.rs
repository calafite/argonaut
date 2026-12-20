// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19

//! output comparison and problem resource-limit parsing.

use super::TestOptions;
use crate::core::compiler::Compiler;
use crate::core::runner::ExecutionResult;
use crate::utils::paths::ProjectLayout;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

/// parsed time and memory constraints used to judge test results.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct ProblemLimits {
    /// maximum allowed runtime per test case in milliseconds.
    pub(super) time_limit_ms: Option<u64>,
    /// maximum allowed memory per test case in megabytes.
    pub(super) memory_limit_mb: Option<usize>,
}

/// evaluates output tokens, execution limits, and source-provided resource limits.
pub(super) struct Evaluation;

impl Evaluation {
    /// detects memory-limit overruns from peak rss or an allocation failure.
    /// a missing limit disables rss comparison, while allocation failures still require a limit.
    ///
    /// # parameters
    /// - `result`: captured process outcome.
    /// - `memory_limit`: optional limit in megabytes.
    ///
    /// # returns
    /// true when the configured memory ceiling was exceeded or allocation failed.
    pub(super) fn is_mle(result: &ExecutionResult, memory_limit: Option<usize>) -> bool {
        let limit_mb = match memory_limit {
            Some(megabytes) => megabytes,
            None => return false,
        };

        let rss_overrun = result.peak_memory_kb > (limit_mb as u64) * 1024;
        let bad_alloc = !result.status.success() && result.stderr.contains("std::bad_alloc");
        rss_overrun || bad_alloc
    }

    /// compares whitespace-delimited output tokens with optional numeric tolerance and case folding.
    /// every token must match and both streams must end together.
    ///
    /// # parameters
    /// - `actual`: output produced by the solution.
    /// - `expected`: expected output text.
    /// - `options`: configured tolerance and case-sensitivity rules.
    ///
    /// # returns
    /// true when all tokens match under the selected comparison rules.
    pub(super) fn check_output(actual: &str, expected: &str, options: &TestOptions) -> bool {
        let mut actual_iter = actual.split_whitespace();
        let mut expected_iter = expected.split_whitespace();

        loop {
            match (actual_iter.next(), expected_iter.next()) {
                (None, None) => return true,
                (Some(actual_token), Some(expected_token)) => {
                    if !Self::tokens_match(actual_token, expected_token, options) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
    }

    /// parses resource limits from the source associated with a compiled binary.
    /// missing metadata, source files, or unreadable input produce empty limits.
    ///
    /// # parameters
    /// - `binary`: compiled solution whose source headers may contain constraints.
    ///
    /// # returns
    /// the first valid time and memory limits found in source comments.
    pub(super) fn parse_limits(binary: &Path) -> ProblemLimits {
        let stem = match binary.file_stem() {
            Some(raw_stem) => raw_stem.to_string_lossy(),
            None => return ProblemLimits::default(),
        };
        let source_file = match Compiler::read_meta(binary) {
            Some(metadata) => metadata.source_path,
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

    /// compares one token using numeric tolerance when both tokens are finite numbers.
    /// nonnumeric or nonfinite values use the configured exact or ascii-insensitive comparison.
    ///
    /// # parameters
    /// - `actual`: token produced by the submitted program.
    /// - `expected`: token expected from the reference output.
    /// - `options`: configured tolerance and case-sensitivity rules.
    ///
    /// # returns
    /// true when the token pair satisfies the selected comparison rules.
    fn tokens_match(actual: &str, expected: &str, options: &TestOptions) -> bool {
        match options.eps {
            Some(tolerance) => match (actual.parse::<f64>(), expected.parse::<f64>()) {
                (Ok(actual_num), Ok(expected_num))
                    if actual_num.is_finite() && expected_num.is_finite() =>
                {
                    let difference = (actual_num - expected_num).abs();
                    let scale = 1.0_f64.max(expected_num.abs());
                    difference <= tolerance * scale
                }
                _ => Self::compare_tokens(actual, expected, options.ignore_case),
            },
            None => Self::compare_tokens(actual, expected, options.ignore_case),
        }
    }

    /// compares nonnumeric tokens exactly or without ascii case differences.
    ///
    /// # parameters
    /// - `actual`: token produced by the submitted program.
    /// - `expected`: token expected from the reference output.
    /// - `ignore_case`: whether ASCII case differences are ignored.
    ///
    /// # returns
    /// true when the tokens match under the selected case rule.
    fn compare_tokens(actual: &str, expected: &str, ignore_case: bool) -> bool {
        if ignore_case {
            actual.eq_ignore_ascii_case(expected)
        } else {
            actual == expected
        }
    }

    /// extracts the first unsigned integer immediately following a named source header.
    ///
    /// # parameters
    /// - `line`: source line containing the label and value.
    /// - `label`: resource-limit header label.
    ///
    /// # returns
    /// the parsed integer, or none when the label or valid digits are absent.
    fn parse_header(line: &str, label: &str) -> Option<u64> {
        let (_, limit_part) = line.split_once(label)?;
        let number_text: String = limit_part
            .chars()
            .skip_while(|character| character.is_whitespace())
            .take_while(|character| character.is_ascii_digit())
            .collect();
        number_text.parse::<u64>().ok()
    }
}
