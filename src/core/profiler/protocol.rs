// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19
//! parses profiler protocol lines and renders their operator-facing output.

use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use colored::Colorize;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::process::ChildStdout;

/// parses protocol lines, retaining valid metrics and reporting input read errors.
pub(super) fn stream_output(stdout: ChildStdout) -> Result<BTreeMap<String, f64>> {
    let mut metrics = BTreeMap::new();
    let reader = BufReader::new(stdout);
    for line_result in reader.lines() {
        let line = line_result.context("failed to read profiler output")?;
        handle_line(&line, &mut metrics);
    }
    Ok(metrics)
}

/// interprets one protocol line and updates collected metrics when applicable.
fn handle_line(line: &str, metrics: &mut BTreeMap<String, f64>) {
    if let Some(section) = line.strip_prefix("@@ARGO_SECTION@@") {
        Ui::section(section);
        return;
    }
    if let Some(stat) = line.strip_prefix("@@ARGO_STAT@@") {
        if let Some((key, value)) = stat.split_once("@@") {
            Ui::meta(key, value);
        }
        return;
    }
    if let Some(info) = line.strip_prefix("@@ARGO_INFO@@") {
        println!("  {} {}", "↳".dimmed(), info.cyan());
        return;
    }
    if let Some(error) = line.strip_prefix("@@ARGO_ERR@@") {
        Ui::warn(error);
        return;
    }
    if let Some((key, value)) = parse_metric(line) {
        metrics.insert(key, value);
    }
}

/// parses one structured metric line, rejecting empty keys and non-finite values.
fn parse_metric(line: &str) -> Option<(String, f64)> {
    let rest = line.strip_prefix("@@ARGO_METRIC@@")?;
    let (key, raw_value) = rest.split_once("@@")?;
    let trimmed_key = key.trim();
    if trimmed_key.is_empty() {
        return None;
    }
    let value = raw_value.trim().parse::<f64>().ok()?;
    if !value.is_finite() {
        return None;
    }
    Some((trimmed_key.to_string(), value))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// accepts a well-formed finite metric and preserves its trimmed key.
    #[test]
    fn parses_metric() {
        assert_eq!(
            parse_metric("@@ARGO_METRIC@@cycles@@ 12345 "),
            Some(("cycles".to_string(), 12345.0))
        );
    }

    /// rejects malformed, empty-key, and non-finite metric lines.
    #[test]
    fn rejects_metrics() {
        assert_eq!(parse_metric("@@ARGO_STAT@@cycles@@123"), None);
        assert_eq!(parse_metric("@@ARGO_METRIC@@@@1.5"), None);
        assert_eq!(parse_metric("@@ARGO_METRIC@@cycles@@not_a_number"), None);
        assert_eq!(parse_metric("@@ARGO_METRIC@@cycles@@NaN"), None);
    }
}
