use crate::config::settings::Configuration;
use crate::core::compiler::{BuildMetadata, Compiler};
use crate::core::runner::Runner;
use crate::core::scaffold::Scaffold;
use crate::utils::paths::{PathUtilities, ProjectLayout};
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use colored::{ColoredString, Colorize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

/// Build configuration context forwarded to the Python profiling engine.
struct ProfileBuildContext {
    /// C++ standard version (e.g., `20`).
    std_version: u32,
    /// Optimization mode identifier (`o3`, `ofast`, or empty for default `-O2`).
    mode: String,
    /// Include search paths forwarded as compiler `-I` flags.
    include_dirs: Vec<String>,
}

impl Default for ProfileBuildContext {
    /// Returns default C++20 release build context with no extra include directories.
    fn default() -> Self {
        Self {
            std_version: 20,
            mode: String::new(),
            include_dirs: Vec::new(),
        }
    }
}

impl ProfileBuildContext {
    /// Resolves C++ standard, optimization mode, and include paths from build metadata or config fallbacks.
    fn resolve(
        meta: Option<&BuildMetadata>,
        config: &Configuration,
        source: Option<&Path>,
    ) -> Self {
        if let Some(m) = meta {
            let include_dirs = m
                .include_dirs
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            return Self {
                std_version: m.std_version,
                mode: m.mode.clone(),
                include_dirs,
            };
        }

        let include_dirs = match source {
            Some(src) => PathUtilities::get_include_dirs(&[], config, src)
                .into_iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            None => config
                .build
                .include_dirs
                .iter()
                .map(|p| PathUtilities::expand_path(p).to_string_lossy().into_owned())
                .collect(),
        };

        Self {
            std_version: config.build.std,
            mode: String::new(),
            include_dirs,
        }
    }

    /// Resolves build context directly from `binary` metadata, falling back to C++20 defaults.
    fn from_binary(binary: &Path) -> Self {
        match Compiler::read_build_meta(binary) {
            Some(meta) => Self {
                std_version: meta.std_version,
                mode: meta.mode,
                include_dirs: meta
                    .include_dirs
                    .into_iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect(),
            },
            None => Self::default(),
        }
    }
}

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

/// Options controlling target resolution, benchmark input, and snapshot persistence or comparison.
#[derive(Debug, Clone, Default)]
pub struct ProfileOptions<'a> {
    /// Optional binary or source target override.
    pub target: Option<&'a str>,
    /// Optional input file or test directory path override.
    pub input: Option<&'a str>,
    /// Optional snapshot name under which to save collected metrics.
    pub save: Option<&'a str>,
    /// Optional baseline snapshot name to compare collected metrics against.
    pub diff: Option<&'a str>,
}

/// Direction of change for a profiled metric relative to a baseline snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricDirection {
    /// Metric moved in a favorable direction (e.g., higher IPC or lower cycles/misses/size).
    Improved,
    /// Metric moved in an unfavorable direction.
    Regressed,
    /// Metric change is negligible (`|delta| < 1e-9`) or non-finite.
    Neutral,
}

/// Classifies a metric change (`current - baseline`) as improved, regressed, or neutral.
pub fn classify_metric_delta(metric: &str, delta: f64) -> MetricDirection {
    if !delta.is_finite() || delta.abs() < 1e-9 {
        return MetricDirection::Neutral;
    }

    let higher_is_better = metric == "ipc" || metric.ends_with("_ipc");
    if higher_is_better {
        if delta > 0.0 {
            MetricDirection::Improved
        } else {
            MetricDirection::Regressed
        }
    } else if delta < 0.0 {
        MetricDirection::Improved
    } else {
        MetricDirection::Regressed
    }
}

/// Coordinates hardware performance profiling, cache analysis, and vectorization diagnostics.
pub struct Profiler;

impl Profiler {
    /// Classifies a metric change (`current - baseline`) as improved, regressed, or neutral.
    pub fn classify_metric_delta(metric: &str, delta: f64) -> MetricDirection {
        classify_metric_delta(metric, delta)
    }

    /// Serializes `snapshot` as pretty-printed JSON at `path`, creating parent directories if needed.
    pub fn save_snapshot(path: &Path, snapshot: &ProfileSnapshot) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!(
                    "Failed to create profile snapshot directory '{}'",
                    parent.display()
                )
            })?;
        }

        let payload = serde_json::to_string_pretty(snapshot)
            .context("Failed to serialize profile snapshot")?;
        fs::write(path, format!("{payload}\n"))
            .with_context(|| format!("Failed to write profile snapshot '{}'", path.display()))
    }

    /// Reads and deserializes a `ProfileSnapshot` JSON file from `path`.
    pub fn load_snapshot(path: &Path) -> Result<ProfileSnapshot> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("Failed to read profile snapshot '{}'", path.display()))?;
        serde_json::from_str(&raw)
            .with_context(|| format!("Failed to parse profile snapshot '{}'", path.display()))
    }

    /// Resolves the target binary, checks build instrumentation, and launches profiling.
    pub fn execute_profile(
        target: Option<&str>,
        input_override: Option<&str>,
        config: &Configuration,
    ) -> Result<()> {
        let options = ProfileOptions {
            target,
            input: input_override,
            save: None,
            diff: None,
        };
        Self::execute_profile_with_options(options, config)
    }

    /// Resolves the target binary, runs profiling, and optionally compares or persists snapshots.
    pub fn execute_profile_with_options(
        options: ProfileOptions<'_>,
        config: &Configuration,
    ) -> Result<()> {
        Self::validate_snapshot_options(&options)?;

        let (binary, display) = Compiler::resolve_test_target(options.target)?;
        let stem = binary
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let layout = ProjectLayout::from_binary(&binary);

        let baseline = match options.diff {
            Some(diff_name) => Some(Self::load_baseline_snapshot(&layout, &stem, diff_name)?),
            None => None,
        };

        Ui::section("Profiler Configuration");
        Ui::meta("target", display);

        let build_meta = Compiler::read_build_meta(&binary);
        Self::warn_if_instrumented(&binary, build_meta.as_ref());

        let source_file = match &build_meta {
            Some(meta) if meta.source_path.exists() => meta.source_path.clone(),
            _ => layout.source_file(&stem),
        };

        let input_path = Self::resolve_input_path(&layout, &stem, options.input);
        let asm_file = Self::resolve_asm_file(&layout, &stem, &source_file);

        let source_file_arg = if source_file.exists() {
            Some(source_file.as_path())
        } else {
            None
        };

        let context = ProfileBuildContext::resolve(build_meta.as_ref(), config, source_file_arg);
        let compiler_cmd = match &build_meta {
            Some(meta) if !meta.compiler.trim().is_empty() => meta.compiler.as_str(),
            _ => config.build.compiler.as_str(),
        };

        let metrics = Self::profile_with_context(
            &binary,
            input_path.as_deref(),
            asm_file.as_deref(),
            source_file_arg,
            Some(Path::new(compiler_cmd)),
            &context,
        )?;

        if let Some(baseline_snapshot) = baseline {
            Self::render_diff_table(&baseline_snapshot, &metrics);
        }

        if let Some(save_name) = options.save {
            Self::persist_snapshot(&layout, &stem, save_name, metrics)?;
        }

        Ok(())
    }

    /// Validates `--save` and `--diff` snapshot names upfront using workspace naming rules.
    fn validate_snapshot_options(options: &ProfileOptions<'_>) -> Result<()> {
        if let Some(save_name) = options.save {
            Scaffold::validate_name(save_name)?;
        }
        if let Some(diff_name) = options.diff {
            Scaffold::validate_name(diff_name)?;
        }
        Ok(())
    }

    /// Loads an existing baseline snapshot for `stem` and `name`, failing clearly if missing.
    fn load_baseline_snapshot(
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
    fn persist_snapshot(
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
    fn render_diff_table(baseline: &ProfileSnapshot, current: &BTreeMap<String, f64>) {
        Ui::section(format!("Profile Comparison vs '{}'", baseline.name));

        let keys: BTreeSet<&String> = baseline.metrics.keys().chain(current.keys()).collect();
        if keys.is_empty() {
            Ui::info("No comparable metrics available for diff.");
            return;
        }

        let metric_width = keys.iter().map(|k| k.len()).max().unwrap_or(6).max(16);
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
            Self::render_diff_row(key, base_opt, curr_opt, metric_width);
        }
    }

    /// Renders a single aligned row in the snapshot comparison table.
    fn render_diff_row(
        metric: &str,
        baseline: Option<f64>,
        current: Option<f64>,
        metric_width: usize,
    ) {
        let base_str = match baseline {
            Some(val) => Self::format_metric_value(metric, val),
            None => "-".to_string(),
        };
        let curr_str = match current {
            Some(val) => Self::format_metric_value(metric, val),
            None => "-".to_string(),
        };

        let (delta_cell, pct_cell) = match (baseline, current) {
            (Some(base_val), Some(curr_val)) => {
                let delta = curr_val - base_val;
                let direction = classify_metric_delta(metric, delta);
                let delta_raw = Self::format_metric_delta(metric, delta);
                let pct_raw = if base_val.abs() > 1e-12 {
                    format!("{:+.2}%", (delta / base_val) * 100.0)
                } else {
                    "n/a".to_string()
                };
                (
                    Self::style_metric_cell(&format!("{delta_raw:>14}"), direction),
                    Self::style_metric_cell(&format!("{pct_raw:>10}"), direction),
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
    fn format_metric_value(metric: &str, value: f64) -> String {
        if Self::is_integer_metric(metric) && value.fract().abs() < 1e-9 {
            format!("{value:.0}")
        } else {
            format!("{value:.2}")
        }
    }

    /// Formats a signed metric difference for display in the comparison table.
    fn format_metric_delta(metric: &str, delta: f64) -> String {
        if Self::is_integer_metric(metric) && delta.fract().abs() < 1e-9 {
            format!("{delta:+.0}")
        } else if delta.abs() > 1e-9 && delta.abs() < 0.01 {
            format!("{delta:+.4}")
        } else {
            format!("{delta:+.2}")
        }
    }

    /// Returns `true` when `metric` measures an integer cycle, instruction, or byte count.
    fn is_integer_metric(metric: &str) -> bool {
        metric == "cycles"
            || metric == "instructions"
            || metric.ends_with("_cycles")
            || metric.ends_with("_bytes")
    }

    /// Applies terminal color styling matching `direction` to a pre-formatted table cell.
    fn style_metric_cell(text: &str, direction: MetricDirection) -> ColoredString {
        match direction {
            MetricDirection::Improved => text.green(),
            MetricDirection::Regressed => text.red(),
            MetricDirection::Neutral => text.dimmed(),
        }
    }

    /// Warns when profiling a debug or sanitizer-instrumented binary that can skew measurements.
    fn warn_if_instrumented(binary: &Path, meta: Option<&BuildMetadata>) {
        let is_debug = match meta {
            Some(m) => m.debug,
            None => false,
        };
        let has_sanitizers = match meta {
            Some(m) => m.sanitizers,
            None => Runner::is_sanitizer_binary(binary),
        };

        let kind = match (is_debug, has_sanitizers) {
            (true, true) => Some("debug and sanitizer-instrumented"),
            (true, false) => Some("debug"),
            (false, true) => Some("sanitizer-instrumented"),
            (false, false) => None,
        };

        if let Some(label) = kind {
            Ui::warn(format!(
                "Profiling a {} binary may skew measurements; rebuild with 'argo build' for accurate results.",
                label
            ));
        }
    }

    /// Selects the input file or test directory from an override, test suite, or default `in.txt`.
    fn resolve_input_path(
        layout: &ProjectLayout,
        stem: &str,
        input_override: Option<&str>,
    ) -> Option<PathBuf> {
        if let Some(user_input) = input_override {
            let path = PathBuf::from(user_input);
            if path.exists() {
                return Some(path);
            }
            return None;
        }

        let test_directory = layout.tests_dir(stem);
        if test_directory.exists() && test_directory.is_dir() {
            return Some(test_directory);
        }

        let default_in = layout.default_input();
        if default_in.exists() {
            return Some(default_in);
        }

        None
    }

    /// Locates an assembly file for `llvm-mca` or warns when missing for an existing source file.
    fn resolve_asm_file(layout: &ProjectLayout, stem: &str, source_file: &Path) -> Option<PathBuf> {
        let local_asm = layout.assembly_local(stem);
        if local_asm.exists() {
            return Some(local_asm);
        }

        let cached_asm = layout.assembly_cached(stem);
        if cached_asm.exists() {
            return Some(cached_asm);
        }

        if source_file.exists() {
            Ui::warn(format!(
                "No assembly file found. Run 'argo peek {}' first to enable microarchitectural analysis (llvm-mca).",
                source_file.display()
            ));
        }

        None
    }

    /// Runs the embedded Python profiling suite against `binary` using inferred build metadata.
    pub fn profile(
        binary: &Path,
        input: Option<&Path>,
        asm: Option<&Path>,
        source: Option<&Path>,
        compiler: Option<&Path>,
    ) -> Result<()> {
        let context = ProfileBuildContext::from_binary(binary);
        let _ = Self::profile_with_context(binary, input, asm, source, compiler, &context)?;
        Ok(())
    }

    /// Materializes `profiler.py`, forwards build context environment variables, and collects metrics.
    fn profile_with_context(
        binary: &Path,
        input: Option<&Path>,
        asm: Option<&Path>,
        source: Option<&Path>,
        compiler: Option<&Path>,
        context: &ProfileBuildContext,
    ) -> Result<BTreeMap<String, f64>> {
        let layout = ProjectLayout::from_binary(binary);
        let profiler_path = layout.profiler_script();

        std::fs::write(&profiler_path, include_str!("profiler.py"))
            .map_err(|e| anyhow::anyhow!("Failed to write profiler script: {}", e))?;

        let include_dirs_json = serde_json::to_string(&context.include_dirs)
            .context("Failed to serialize include directories")?;

        let python_cmd = if cfg!(windows) { "python" } else { "python3" };
        let mut cmd = Command::new(python_cmd);
        cmd.arg(&profiler_path).arg(binary);
        cmd.env("ARGO_CPP_STD", context.std_version.to_string());
        cmd.env("ARGO_BUILD_MODE", &context.mode);
        cmd.env("ARGO_INCLUDE_DIRS", include_dirs_json);

        if let Some(i) = input {
            cmd.arg(i);
            Ui::meta("input", i.display());
        } else {
            cmd.arg("none");
            cmd.stdin(Stdio::inherit());
            Ui::meta("input", "interactive");
        }

        Self::push_optional_arg(&mut cmd, asm);
        Self::push_optional_arg(&mut cmd, source);
        Self::push_optional_arg(&mut cmd, compiler);

        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| anyhow::anyhow!("Failed to spawn Python profiler wrapper: {}", e))?;

        let metrics = match child.stdout.take() {
            Some(stdout) => Self::stream_profiler_output(stdout),
            None => BTreeMap::new(),
        };

        let status = child.wait()?;
        if !status.success() {
            Self::report_child_failure(&mut child);
        }

        Ok(metrics)
    }

    /// Appends `arg` to `cmd` when present, or `"none"` as a positional placeholder.
    fn push_optional_arg(cmd: &mut Command, arg: Option<&Path>) {
        match arg {
            Some(path) => cmd.arg(path),
            None => cmd.arg("none"),
        };
    }

    /// Parses a structured `@@ARGO_METRIC@@<key>@@<float>` line, returning `None` if malformed.
    fn parse_metric_line(line: &str) -> Option<(String, f64)> {
        let rest = line.strip_prefix("@@ARGO_METRIC@@")?;
        let (key, raw_val) = rest.split_once("@@")?;
        let trimmed_key = key.trim();
        if trimmed_key.is_empty() {
            return None;
        }
        let value = raw_val.trim().parse::<f64>().ok()?;
        if !value.is_finite() {
            return None;
        }
        Some((trimmed_key.to_string(), value))
    }

    /// Parses protocol-prefixed lines from `profiler.py` stdout, renders UI lines, and collects metrics.
    fn stream_profiler_output(stdout: ChildStdout) -> BTreeMap<String, f64> {
        let mut metrics = BTreeMap::new();
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if let Some(section) = line.strip_prefix("@@ARGO_SECTION@@") {
                Ui::section(section);
            } else if let Some(stat) = line.strip_prefix("@@ARGO_STAT@@") {
                let parts: Vec<&str> = stat.splitn(2, "@@").collect();
                if parts.len() == 2 {
                    Ui::meta(parts[0], parts[1]);
                }
            } else if let Some(info) = line.strip_prefix("@@ARGO_INFO@@") {
                println!("  {} {}", "↳".dimmed(), info.cyan());
            } else if let Some(err) = line.strip_prefix("@@ARGO_ERR@@") {
                Ui::warn(err);
            } else if let Some((key, value)) = Self::parse_metric_line(&line) {
                metrics.insert(key, value);
            }
        }
        metrics
    }

    /// Prints the first line of `profiler.py` stderr when the subprocess exits unsuccessfully.
    fn report_child_failure(child: &mut Child) {
        let mut stderr_msg = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let mut reader = BufReader::new(&mut stderr);
            let _ = reader.read_line(&mut stderr_msg);
        }
        if !stderr_msg.trim().is_empty() {
            Ui::fail(format!("Profiler engine failed: {}", stderr_msg.trim()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies `ProfileBuildContext::resolve` prefers `BuildMetadata` over config defaults.
    #[test]
    fn resolve_prefers_build_metadata_when_present() {
        let config = Configuration::default();
        let meta = BuildMetadata {
            source_path: PathBuf::from("/tmp/sol.cpp"),
            source_mtime_secs: 1,
            compiler: "clang++".to_string(),
            std_version: 23,
            mode: "o3".to_string(),
            debug: false,
            sanitizers: false,
            include_dirs: vec![PathBuf::from("/custom/inc")],
        };

        let ctx = ProfileBuildContext::resolve(Some(&meta), &config, None);
        assert_eq!(ctx.std_version, 23);
        assert_eq!(ctx.mode, "o3");
        assert_eq!(ctx.include_dirs, vec!["/custom/inc"]);
    }

    /// Verifies `ProfileBuildContext::resolve` falls back to config when metadata is missing.
    #[test]
    fn resolve_falls_back_to_config_without_metadata() {
        let mut config = Configuration::default();
        config.build.std = 17;
        config.build.include_dirs = vec!["/opt/cp/include".to_string()];

        let ctx = ProfileBuildContext::resolve(None, &config, None);
        assert_eq!(ctx.std_version, 17);
        assert_eq!(ctx.mode, "");
        assert_eq!(ctx.include_dirs, vec!["/opt/cp/include"]);
    }

    /// Verifies `Profiler::parse_metric_line` parses valid metric lines and ignores malformed inputs.
    #[test]
    fn parse_metric_line_handles_valid_and_invalid_inputs() {
        assert_eq!(
            Profiler::parse_metric_line("@@ARGO_METRIC@@cycles@@12345"),
            Some(("cycles".to_string(), 12345.0))
        );
        assert_eq!(
            Profiler::parse_metric_line("@@ARGO_METRIC@@mca_hot_loop_ipc@@ 1.94 "),
            Some(("mca_hot_loop_ipc".to_string(), 1.94))
        );
        assert_eq!(
            Profiler::parse_metric_line("@@ARGO_STAT@@cycles@@123"),
            None
        );
        assert_eq!(Profiler::parse_metric_line("@@ARGO_METRIC@@@@1.5"), None);
        assert_eq!(
            Profiler::parse_metric_line("@@ARGO_METRIC@@cycles@@not_a_number"),
            None
        );
        assert_eq!(
            Profiler::parse_metric_line("@@ARGO_METRIC@@cycles@@NaN"),
            None
        );
    }
}
