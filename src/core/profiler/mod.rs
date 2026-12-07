use crate::config::settings::Configuration;
use crate::core::compiler::{BuildMetadata, Compiler};
use crate::core::runner::Runner;
use crate::utils::paths::{PathUtilities, ProjectLayout};
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use colored::Colorize;
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};

/// Snapshot persistence, comparison, and delta classification helpers.
mod snapshot;

pub use snapshot::{MetricTrend, ProfileSnapshot, classify_delta};

/// Build configuration context forwarded to the Python profiling engine.
struct BuildContext {
    /// C++ standard version (e.g., `20`).
    std_version: u32,
    /// Optimization mode identifier (`o3`, `ofast`, or empty for default `-O2`).
    mode: String,
    /// Include search paths forwarded as compiler `-I` flags.
    include_dirs: Vec<String>,
}

impl Default for BuildContext {
    /// Returns default C++20 release build context with no extra include directories.
    fn default() -> Self {
        Self {
            std_version: 20,
            mode: String::new(),
            include_dirs: Vec::new(),
        }
    }
}

impl BuildContext {
    /// Resolves C++ standard, optimization mode, and include paths from build metadata or config fallbacks.
    fn resolve(
        meta: Option<&BuildMetadata>,
        config: &Configuration,
        source: Option<&Path>,
    ) -> Self {
        if let Some(build_meta) = meta {
            let include_dirs = build_meta
                .include_dirs
                .iter()
                .map(|dir| dir.to_string_lossy().into_owned())
                .collect();
            return Self {
                std_version: build_meta.std_version,
                mode: build_meta.mode.clone(),
                include_dirs,
            };
        }

        let include_dirs = match source {
            Some(src) => PathUtilities::include_dirs(&[], config, src)
                .into_iter()
                .map(|dir| dir.to_string_lossy().into_owned())
                .collect(),
            None => config
                .build
                .include_dirs
                .iter()
                .map(|dir| {
                    PathUtilities::expand_path(dir)
                        .to_string_lossy()
                        .into_owned()
                })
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
        match Compiler::read_meta(binary) {
            Some(build_meta) => Self {
                std_version: build_meta.std_version,
                mode: build_meta.mode,
                include_dirs: build_meta
                    .include_dirs
                    .into_iter()
                    .map(|dir| dir.to_string_lossy().into_owned())
                    .collect(),
            },
            None => Self::default(),
        }
    }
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

/// Coordinates hardware performance profiling, cache analysis, and vectorization diagnostics.
pub struct Profiler;

impl Profiler {
    /// Resolves the target binary, checks build instrumentation, and launches profiling.
    pub fn execute_profile(
        target: Option<&str>,
        input: Option<&str>,
        config: &Configuration,
    ) -> Result<()> {
        let options = ProfileOptions {
            target,
            input,
            save: None,
            diff: None,
        };
        Self::profile_with(options, config)
    }

    /// Resolves the target binary, runs profiling, and optionally compares or persists snapshots.
    pub fn profile_with(options: ProfileOptions<'_>, config: &Configuration) -> Result<()> {
        Self::validate_names(&options)?;

        let (binary, display) = Compiler::resolve_target(options.target)?;
        let stem = binary
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let layout = ProjectLayout::from_binary(&binary);

        let baseline = match options.diff {
            Some(diff_name) => Some(Self::load_baseline(&layout, &stem, diff_name)?),
            None => None,
        };

        Ui::section("Profiler Configuration");
        Ui::meta("target", display);

        let build_meta = Compiler::read_meta(&binary);
        Self::warn_instrumented(&binary, build_meta.as_ref());

        let source_file = match &build_meta {
            Some(meta) if meta.source_path.exists() => meta.source_path.clone(),
            _ => layout.source_file(&stem),
        };

        let input_path = Self::resolve_input(&layout, &stem, options.input);
        let asm_file = Self::resolve_asm(&layout, &stem, &source_file);

        let source_arg = if source_file.exists() {
            Some(source_file.as_path())
        } else {
            None
        };

        let context = BuildContext::resolve(build_meta.as_ref(), config, source_arg);
        let compiler_cmd = match &build_meta {
            Some(meta) if !meta.compiler.trim().is_empty() => meta.compiler.as_str(),
            _ => config.build.compiler.as_str(),
        };

        let metrics = Self::run_context(
            &binary,
            input_path.as_deref(),
            asm_file.as_deref(),
            source_arg,
            Some(Path::new(compiler_cmd)),
            &context,
        )?;

        if let Some(baseline_snap) = baseline {
            Self::render_diff(&baseline_snap, &metrics);
        }

        if let Some(save_name) = options.save {
            Self::persist_snapshot(&layout, &stem, save_name, metrics)?;
        }

        Ok(())
    }

    /// Warns when profiling a debug or sanitizer-instrumented binary that can skew measurements.
    fn warn_instrumented(binary: &Path, meta: Option<&BuildMetadata>) {
        let is_debug = match meta {
            Some(build_meta) => build_meta.debug,
            None => false,
        };
        let has_sanitizers = match meta {
            Some(build_meta) => build_meta.sanitizers,
            None => Runner::has_sanitizer(binary),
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
    fn resolve_input(layout: &ProjectLayout, stem: &str, input: Option<&str>) -> Option<PathBuf> {
        if let Some(user_input) = input {
            let path = PathBuf::from(user_input);
            if path.exists() {
                return Some(path);
            }
            return None;
        }

        let test_dir = layout.tests_dir(stem);
        if test_dir.exists() && test_dir.is_dir() {
            return Some(test_dir);
        }

        let default_in = layout.default_input();
        if default_in.exists() {
            return Some(default_in);
        }

        None
    }

    /// Locates an assembly file for `llvm-mca` or warns when missing for an existing source file.
    fn resolve_asm(layout: &ProjectLayout, stem: &str, source_file: &Path) -> Option<PathBuf> {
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
        let context = BuildContext::from_binary(binary);
        let _ = Self::run_context(binary, input, asm, source, compiler, &context)?;
        Ok(())
    }

    /// Materializes `profiler.py`, forwards build context environment variables, and collects metrics.
    fn run_context(
        binary: &Path,
        input: Option<&Path>,
        asm: Option<&Path>,
        source: Option<&Path>,
        compiler: Option<&Path>,
        context: &BuildContext,
    ) -> Result<BTreeMap<String, f64>> {
        let layout = ProjectLayout::from_binary(binary);
        let script_path = layout.profiler_script();

        let write_err = || format!("Failed to write profiler script: {}", script_path.display());
        fs::write(&script_path, include_str!("../profiler.py")).with_context(write_err)?;

        let dirs_json = serde_json::to_string(&context.include_dirs)
            .context("Failed to serialize include directories")?;

        let python_cmd = if cfg!(windows) { "python" } else { "python3" };
        let mut cmd = Command::new(python_cmd);
        cmd.arg(&script_path).arg(binary);
        cmd.env("ARGO_CPP_STD", context.std_version.to_string());
        cmd.env("ARGO_BUILD_MODE", &context.mode);
        cmd.env("ARGO_INCLUDE_DIRS", dirs_json);

        if let Some(input_path) = input {
            cmd.arg(input_path);
            Ui::meta("input", input_path.display());
        } else {
            cmd.arg("none");
            cmd.stdin(Stdio::inherit());
            Ui::meta("input", "interactive");
        }

        Self::push_arg(&mut cmd, asm);
        Self::push_arg(&mut cmd, source);
        Self::push_arg(&mut cmd, compiler);

        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        let spawn_err = || "Failed to spawn Python profiler wrapper";
        let mut child = cmd.spawn().with_context(spawn_err)?;

        let metrics = match child.stdout.take() {
            Some(stdout) => Self::stream_output(stdout),
            None => BTreeMap::new(),
        };

        let status = child.wait()?;
        if !status.success() {
            Self::report_failure(&mut child);
        }

        Ok(metrics)
    }

    /// Appends `arg` to `cmd` when present, or `"none"` as a positional placeholder.
    fn push_arg(cmd: &mut Command, arg: Option<&Path>) {
        match arg {
            Some(path) => cmd.arg(path),
            None => cmd.arg("none"),
        };
    }

    /// Parses a structured `@@ARGO_METRIC@@<key>@@<float>` line, returning `None` if malformed.
    fn parse_metric(line: &str) -> Option<(String, f64)> {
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
    fn stream_output(stdout: ChildStdout) -> BTreeMap<String, f64> {
        let mut metrics = BTreeMap::new();
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            Self::handle_line(&line, &mut metrics);
        }
        metrics
    }

    /// Processes a single protocol-prefixed line emitted by `profiler.py`.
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
        if let Some(err) = line.strip_prefix("@@ARGO_ERR@@") {
            Ui::warn(err);
            return;
        }
        if let Some((key, value)) = Self::parse_metric(line) {
            metrics.insert(key, value);
        }
    }

    /// Prints the first line of `profiler.py` stderr when the subprocess exits unsuccessfully.
    fn report_failure(child: &mut Child) {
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

    /// Verifies `BuildContext::resolve` prefers `BuildMetadata` over config defaults.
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

        let ctx = BuildContext::resolve(Some(&meta), &config, None);
        assert_eq!(ctx.std_version, 23);
        assert_eq!(ctx.mode, "o3");
        assert_eq!(ctx.include_dirs, vec!["/custom/inc"]);
    }

    /// Verifies `BuildContext::resolve` falls back to config when metadata is missing.
    #[test]
    fn resolve_falls_back_to_config_without_metadata() {
        let mut config = Configuration::default();
        config.build.std = 17;
        config.build.include_dirs = vec!["/opt/cp/include".to_string()];

        let ctx = BuildContext::resolve(None, &config, None);
        assert_eq!(ctx.std_version, 17);
        assert_eq!(ctx.mode, "");
        assert_eq!(ctx.include_dirs, vec!["/opt/cp/include"]);
    }

    /// Verifies `Profiler::parse_metric` parses valid metric lines and ignores malformed inputs.
    #[test]
    fn parse_metric_handles_valid_and_invalid_inputs() {
        assert_eq!(
            Profiler::parse_metric("@@ARGO_METRIC@@cycles@@12345"),
            Some(("cycles".to_string(), 12345.0))
        );
        assert_eq!(
            Profiler::parse_metric("@@ARGO_METRIC@@mca_hot_loop_ipc@@ 1.94 "),
            Some(("mca_hot_loop_ipc".to_string(), 1.94))
        );
        assert_eq!(Profiler::parse_metric("@@ARGO_STAT@@cycles@@123"), None);
        assert_eq!(Profiler::parse_metric("@@ARGO_METRIC@@@@1.5"), None);
        assert_eq!(
            Profiler::parse_metric("@@ARGO_METRIC@@cycles@@not_a_number"),
            None
        );
        assert_eq!(Profiler::parse_metric("@@ARGO_METRIC@@cycles@@NaN"), None);
    }
}
