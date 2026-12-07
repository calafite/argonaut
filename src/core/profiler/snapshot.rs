use super::{ProfileOptions, Profiler};
use crate::core::scaffold::Scaffold;
use crate::utils::paths::ProjectLayout;
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use colored::{ColoredString, Colorize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Persisted snapshot of structured numeric profiler metrics for a target binary.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Default, PartialEq)]
pub struct ProfileSnapshot {
    /// User-supplied snapshot identifier.
    pub name: String,
    /// Unix epoch timestamp in seconds when the snapshot was captured.
    pub timestamp_secs: u64,
    /// Collected numeric metrics keyed by canonical metric identifier.
    pub metrics: BTreeMap<String, f64>,
}

/// Direction of change for a profiled metric relative to a baseline snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricTrend {
    /// Metric moved in a favorable direction (e.g., higher IPC or lower cycles/misses/size).
    Improved,
    /// Metric moved in an unfavorable direction.
    Regressed,
    /// Metric change is negligible (`|delta| < 1e-9`) or non-finite.
    Neutral,
}

/// Classifies a metric change (`current - baseline`) as improved, regressed, or neutral.
pub fn classify_delta(metric: &str, delta: f64) -> MetricTrend {
    if !delta.is_finite() || delta.abs() < 1e-9 {
        return MetricTrend::Neutral;
    }

    let prefer_high = metric == "ipc" || metric.ends_with("_ipc");
    if prefer_high {
        if delta > 0.0 {
            MetricTrend::Improved
        } else {
            MetricTrend::Regressed
        }
    } else if delta < 0.0 {
        MetricTrend::Improved
    } else {
        MetricTrend::Regressed
    }
}

impl Profiler {
    /// Classifies a metric change (`current - baseline`) as improved, regressed, or neutral.
    pub fn classify_delta(metric: &str, delta: f64) -> MetricTrend {
        classify_delta(metric, delta)
    }

    /// Serializes `snapshot` as pretty-printed JSON at `path`, creating parent directories if needed.
    pub fn save_snapshot(path: &Path, snapshot: &ProfileSnapshot) -> Result<()> {
        if let Some(parent) = path.parent() {
            let dir_err = || {
                format!(
                    "Failed to create profile snapshot directory '{}'",
                    parent.display()
                )
            };
            fs::create_dir_all(parent).with_context(dir_err)?;
        }

        let payload = serde_json::to_string_pretty(snapshot)
            .context("Failed to serialize profile snapshot")?;
        let write_err = || format!("Failed to write profile snapshot '{}'", path.display());
        fs::write(path, format!("{payload}\n")).with_context(write_err)
    }

    /// Reads and deserializes a `ProfileSnapshot` JSON file from `path`.
    pub fn load_snapshot(path: &Path) -> Result<ProfileSnapshot> {
        let read_err = || format!("Failed to read profile snapshot '{}'", path.display());
        let raw = fs::read_to_string(path).with_context(read_err)?;

        let parse_err = || format!("Failed to parse profile snapshot '{}'", path.display());
        serde_json::from_str(&raw).with_context(parse_err)
    }

    /// Validates `--save` and `--diff` snapshot names upfront using workspace naming rules.
    pub(super) fn validate_names(options: &ProfileOptions<'_>) -> Result<()> {
        if let Some(save_name) = options.save {
            Scaffold::validate_name(save_name)?;
        }
        if let Some(diff_name) = options.diff {
            Scaffold::validate_name(diff_name)?;
        }
        Ok(())
    }

    /// Loads an existing baseline snapshot for `stem` and `name`, failing clearly if missing.
    pub(super) fn load_baseline(
        layout: &ProjectLayout,
        stem: &str,
        name: &str,
    ) -> Result<ProfileSnapshot> {
        let path = layout.profile_snapshot(stem, name);
        if !path.exists() {
            anyhow::bail!(
                "Baseline profile snapshot '{}' not found at '{}'. Save one first with '--save {}'.",
                name,
                path.display(),
                name
            );
        }
        Self::load_snapshot(&path)
    }

    /// Persists captured `metrics` as a timestamped snapshot named `name` under `.argo/profiles/<stem>`.
    pub(super) fn persist_snapshot(
        layout: &ProjectLayout,
        stem: &str,
        name: &str,
        metrics: BTreeMap<String, f64>,
    ) -> Result<()> {
        let timestamp_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let snapshot = ProfileSnapshot {
            name: name.to_string(),
            timestamp_secs,
            metrics,
        };
        let path = layout.profile_snapshot(stem, name);
        Self::save_snapshot(&path, &snapshot)?;
        Ui::ok(format!(
            "Saved profile snapshot '{}' to {}",
            name,
            path.display()
        ));
        Ok(())
    }

    /// Prints a colorized comparison table contrasting `current` metrics against `baseline`.
    pub(super) fn render_diff(baseline: &ProfileSnapshot, current: &BTreeMap<String, f64>) {
        Ui::section(format!("Profile Comparison vs '{}'", baseline.name));

        let keys: BTreeSet<&String> = baseline.metrics.keys().chain(current.keys()).collect();
        if keys.is_empty() {
            Ui::info("No comparable metrics available for diff.");
            return;
        }

        let metric_width = keys.iter().map(|key| key.len()).max().unwrap_or(6).max(16);
        println!(
            "  {:<width$}  {:>14}  {:>14}  {:>14}  {:>10}",
            "Metric".bold(),
            "Baseline".bold(),
            "Current".bold(),
            "Delta".bold(),
            "% Change".bold(),
            width = metric_width
        );

        for key in keys {
            let base_opt = baseline.metrics.get(key).copied();
            let curr_opt = current.get(key).copied();
            Self::render_row(key, base_opt, curr_opt, metric_width);
        }
    }

    /// Renders a single aligned row in the snapshot comparison table.
    fn render_row(metric: &str, baseline: Option<f64>, current: Option<f64>, metric_width: usize) {
        let base_str = match baseline {
            Some(val) => Self::format_value(metric, val),
            None => "-".to_string(),
        };
        let curr_str = match current {
            Some(val) => Self::format_value(metric, val),
            None => "-".to_string(),
        };

        let (delta_cell, pct_cell) = match (baseline, current) {
            (Some(base_val), Some(curr_val)) => {
                let delta = curr_val - base_val;
                let trend = classify_delta(metric, delta);
                let delta_raw = Self::format_delta(metric, delta);
                let pct_raw = Self::format_pct(base_val, delta);
                (
                    Self::color_trend(&format!("{delta_raw:>14}"), trend),
                    Self::color_trend(&format!("{pct_raw:>10}"), trend),
                )
            }
            _ => (
                format!("{:>14}", "n/a").dimmed(),
                format!("{:>10}", "n/a").dimmed(),
            ),
        };

        println!(
            "  {:<width$}  {:>14}  {:>14}  {}  {}",
            metric,
            base_str,
            curr_str,
            delta_cell,
            pct_cell,
            width = metric_width
        );
    }

    /// Formats a metric value according to whether `metric` represents an integer count or a rate.
    fn format_value(metric: &str, value: f64) -> String {
        if Self::is_integer(metric) && value.fract().abs() < 1e-9 {
            format!("{value:.0}")
        } else {
            format!("{value:.2}")
        }
    }

    /// Formats a signed metric difference for display in the comparison table.
    fn format_delta(metric: &str, delta: f64) -> String {
        if Self::is_integer(metric) && delta.fract().abs() < 1e-9 {
            format!("{delta:+.0}")
        } else if delta.abs() > 1e-9 && delta.abs() < 0.01 {
            format!("{delta:+.4}")
        } else {
            format!("{delta:+.2}")
        }
    }

    /// Formats a relative percentage change string for a non-zero baseline value.
    fn format_pct(base_val: f64, delta: f64) -> String {
        if base_val.abs() > 1e-12 {
            format!("{:+.2}%", (delta / base_val) * 100.0)
        } else {
            "n/a".to_string()
        }
    }

    /// Returns `true` when `metric` measures an integer cycle, instruction, or byte count.
    fn is_integer(metric: &str) -> bool {
        metric == "cycles"
            || metric == "instructions"
            || metric.ends_with("_cycles")
            || metric.ends_with("_bytes")
    }

    /// Applies terminal color styling matching `trend` to a pre-formatted table cell.
    fn color_trend(text: &str, trend: MetricTrend) -> ColoredString {
        match trend {
            MetricTrend::Improved => text.green(),
            MetricTrend::Regressed => text.red(),
            MetricTrend::Neutral => text.dimmed(),
        }
    }
}
