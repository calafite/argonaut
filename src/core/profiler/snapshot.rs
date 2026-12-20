// author: Walter Linhares
// created: 2026-12-07
// modified: 2026-12-19
//! snapshot persistence, metric trends, and comparison rendering.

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

/// persisted snapshot of structured numeric profiler metrics for one target binary.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Default, PartialEq)]
pub struct ProfileSnapshot {
    /// user-supplied snapshot identifier.
    pub name: String,
    /// Unix epoch timestamp in seconds at capture time.
    pub timestamp_secs: u64,
    /// numeric measurements keyed by canonical metric identifier.
    pub metrics: BTreeMap<String, f64>,
}

/// direction of change for a profiled metric relative to its baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricTrend {
    /// metric moved favorably, such as higher IPC or fewer cycles, misses, or bytes.
    Improved,
    /// metric moved unfavorably relative to its baseline.
    Regressed,
    /// change is non-finite or smaller than the neutral threshold.
    Neutral,
}

/// classify a metric delta as improved, regressed, or neutral.
///
/// prefer higher IPC; for other metrics, prefer lower values. non-finite and near-zero
/// changes are neutral. delta is the current value minus the baseline value.
/// return the trend classification without failing.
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
    /// classify a metric delta using the shared trend rules.
    ///
    /// metric identifies the measurement, and delta is current minus baseline.
    /// return the trend classification.
    pub fn classify_delta(metric: &str, delta: f64) -> MetricTrend {
        classify_delta(metric, delta)
    }

    /// save a snapshot as pretty-printed JSON and create missing parent directories.
    ///
    /// path selects the destination and snapshot supplies the persisted values.
    /// return contextual errors on directory creation, serialization, or writing failure.
    pub fn save_snapshot(path: &Path, snapshot: &ProfileSnapshot) -> Result<()> {
        if let Some(parent) = path.parent() {
            let directory_error = || {
                format!(
                    "Failed to create profile snapshot directory '{}'",
                    parent.display()
                )
            };
            fs::create_dir_all(parent).with_context(directory_error)?;
        }

        let payload = serde_json::to_string_pretty(snapshot)
            .context("Failed to serialize profile snapshot")?;
        let write_error = || format!("Failed to write profile snapshot '{}'", path.display());
        fs::write(path, format!("{payload}\n")).with_context(write_error)
    }

    /// load one snapshot from a JSON file at the supplied path.
    ///
    /// return contextual errors for read failures or malformed JSON.
    pub fn load_snapshot(path: &Path) -> Result<ProfileSnapshot> {
        let read_error = || format!("Failed to read profile snapshot '{}'", path.display());
        let raw = fs::read_to_string(path).with_context(read_error)?;

        let parse_error = || format!("Failed to parse profile snapshot '{}'", path.display());
        serde_json::from_str(&raw).with_context(parse_error)
    }

    /// validate optional save and diff names before profiler work begins.
    ///
    /// apply workspace naming rules and return the first validation error, if any.
    pub(super) fn validate_names(options: &ProfileOptions<'_>) -> Result<()> {
        if let Some(save_name) = options.save {
            Scaffold::validate_name(save_name)?;
        }
        if let Some(diff_name) = options.diff {
            Scaffold::validate_name(diff_name)?;
        }
        Ok(())
    }

    /// load a named baseline for the selected target stem.
    ///
    /// return a clear error when the snapshot is absent or cannot be parsed.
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

    /// persist captured metrics with the current Unix timestamp under workspace profiles.
    ///
    /// report the saved path after a successful write and propagate persistence errors.
    pub(super) fn persist_snapshot(
        layout: &ProjectLayout,
        stem: &str,
        name: &str,
        metrics: BTreeMap<String, f64>,
    ) -> Result<()> {
        let timestamp_seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let snapshot = ProfileSnapshot {
            name: name.to_string(),
            timestamp_secs: timestamp_seconds,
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

    /// render a sorted table comparing baseline and current metrics.
    ///
    /// represent measurements missing from either side as unavailable.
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
            let baseline_value = baseline.metrics.get(key).copied();
            let current_value = current.get(key).copied();
            Self::render_row(key, baseline_value, current_value, metric_width);
        }
    }

    /// render one aligned row with trend colors and unavailable cells for missing values.
    fn render_row(metric: &str, baseline: Option<f64>, current: Option<f64>, metric_width: usize) {
        let baseline_text = match baseline {
            Some(value) => Self::format_value(metric, value),
            None => "-".to_string(),
        };
        let current_text = match current {
            Some(value) => Self::format_value(metric, value),
            None => "-".to_string(),
        };

        let (delta_cell, percent_cell) = match (baseline, current) {
            (Some(baseline_value), Some(current_value)) => {
                let delta = current_value - baseline_value;
                let trend = classify_delta(metric, delta);
                let delta_text = Self::format_delta(metric, delta);
                let percent_text = Self::format_percent(baseline_value, delta);
                (
                    Self::color_trend(&format!("{delta_text:>14}"), trend),
                    Self::color_trend(&format!("{percent_text:>10}"), trend),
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
            baseline_text,
            current_text,
            delta_cell,
            percent_cell,
            width = metric_width
        );
    }

    /// format integer-like counts without decimals and other metrics with two decimals.
    fn format_value(metric: &str, value: f64) -> String {
        if Self::is_integer(metric) && value.fract().abs() < 1e-9 {
            format!("{value:.0}")
        } else {
            format!("{value:.2}")
        }
    }

    /// format a signed metric difference for the comparison table.
    fn format_delta(metric: &str, delta: f64) -> String {
        if Self::is_integer(metric) && delta.fract().abs() < 1e-9 {
            format!("{delta:+.0}")
        } else if delta.abs() > 1e-9 && delta.abs() < 0.01 {
            format!("{delta:+.4}")
        } else {
            format!("{delta:+.2}")
        }
    }

    /// format a relative percentage change or mark a zero baseline unavailable.
    fn format_percent(baseline_value: f64, delta: f64) -> String {
        if baseline_value.abs() > 1e-12 {
            format!("{:+.2}%", (delta / baseline_value) * 100.0)
        } else {
            "n/a".to_string()
        }
    }

    /// identify metrics that represent integer cycle, instruction, or byte counts.
    fn is_integer(metric: &str) -> bool {
        metric == "cycles"
            || metric == "instructions"
            || metric.ends_with("_cycles")
            || metric.ends_with("_bytes")
    }

    /// apply terminal color styling that reflects the selected metric trend.
    fn color_trend(text: &str, trend: MetricTrend) -> ColoredString {
        match trend {
            MetricTrend::Improved => text.green(),
            MetricTrend::Regressed => text.red(),
            MetricTrend::Neutral => text.dimmed(),
        }
    }
}
