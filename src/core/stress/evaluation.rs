// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19

//! solution verdict evaluation and custom checker execution.

use super::{
    AUX_TIMEOUT_MS, PreparedBinary, PreparedExecutables, StressConfig, StressFailure, StressTester,
    WorkerScratch,
};
use crate::core::runner::{ExecutionResult, Runner};
use crate::core::tester::{TestOptions, Tester};
use anyhow::{Context, Result};
use std::fs;

/// classifies candidate timeout, memory, and runtime failures before output comparison.
pub(super) fn check_solution(
    seed: usize,
    solution_result: &ExecutionResult,
    input: &str,
    expected: &str,
    memory_limit_mb: Option<usize>,
) -> Option<StressFailure> {
    let time_ms = solution_result.time_nanos as f64 / 1_000_000.0;
    if solution_result.timed_out {
        return Some(StressFailure {
            seed,
            verdict: "TLE".to_string(),
            detail: format!("Time Limit Exceeded ({time_ms:.2} ms)"),
            input: input.to_string(),
            expected: expected.to_string(),
            actual: solution_result.stdout.clone(),
        });
    }

    if Tester::is_mle(solution_result, memory_limit_mb) {
        return Some(StressFailure {
            seed,
            verdict: "MLE".to_string(),
            detail: format!(
                "Memory Limit Exceeded ({} KB)",
                solution_result.peak_memory_kb
            ),
            input: input.to_string(),
            expected: expected.to_string(),
            actual: solution_result.stdout.clone(),
        });
    }

    if !solution_result.status.success() {
        let trimmed_stderr = solution_result.stderr.trim();
        let detail = if trimmed_stderr.is_empty() {
            format!("Runtime Error ({})", solution_result.status)
        } else {
            format!(
                "Runtime Error ({}): {trimmed_stderr}",
                solution_result.status
            )
        };
        return Some(StressFailure {
            seed,
            verdict: "RTE".to_string(),
            detail,
            input: input.to_string(),
            expected: expected.to_string(),
            actual: solution_result.stdout.clone(),
        });
    }

    None
}

/// compares candidate output with the reference using a custom checker or token rules.
pub(super) fn compare_output(
    seed: usize,
    executables: &PreparedExecutables,
    stress_config: &StressConfig,
    scratch: &WorkerScratch,
    input: &str,
    expected: &str,
    actual: &str,
) -> Result<Option<StressFailure>> {
    if let Some(checker) = &executables.checker {
        return run_checker(seed, checker, scratch, input, expected, actual);
    }

    let options = TestOptions {
        eps: stress_config.eps,
        ignore_case: stress_config.ignore_case,
        ..TestOptions::default()
    };
    if Tester::check_output(actual, expected, &options) {
        return Ok(None);
    }

    Ok(Some(StressFailure {
        seed,
        verdict: "WA".to_string(),
        detail: "Output mismatch against brute-force reference".to_string(),
        input: input.to_string(),
        expected: expected.to_string(),
        actual: actual.to_string(),
    }))
}

/// invokes a custom checker and maps its failure or timeout to a wrong-answer result.
fn run_checker(
    seed: usize,
    checker: &PreparedBinary,
    scratch: &WorkerScratch,
    input: &str,
    expected: &str,
    actual: &str,
) -> Result<Option<StressFailure>> {
    let actual_error = || {
        format!(
            "Failed to write checker actual output to {}",
            scratch.check_actual.display()
        )
    };
    fs::write(&scratch.check_actual, actual).with_context(actual_error)?;

    let expected_error = || {
        format!(
            "Failed to write checker expected output to {}",
            scratch.check_expected.display()
        )
    };
    fs::write(&scratch.check_expected, expected).with_context(expected_error)?;

    let checker_args = [
        scratch.gen_input.to_string_lossy().into_owned(),
        scratch.check_actual.to_string_lossy().into_owned(),
        scratch.check_expected.to_string_lossy().into_owned(),
    ];
    let checker_flags = StressTester::build_flags(checker, Some(AUX_TIMEOUT_MS), None);
    let checker_result = Runner::run_args(
        &checker.path,
        &checker_args,
        &scratch.gen_input,
        checker_flags,
    )?;

    if !checker_result.timed_out && checker_result.status.success() {
        return Ok(None);
    }

    let trimmed_stderr = checker_result.stderr.trim();
    let detail = if checker_result.timed_out {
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
