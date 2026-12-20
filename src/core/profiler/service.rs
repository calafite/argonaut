// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19
//! target resolution, profiler execution, and child process handling.

use super::context::BuildContext;
use super::{bundle, protocol};
use crate::config::settings::Configuration;
use crate::core::compiler::{BuildMetadata, Compiler};
use crate::core::runner::Runner;
use crate::utils::paths::ProjectLayout;
use crate::utils::temp::TempDir;
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// options controlling target resolution, benchmark input, and snapshot persistence or comparison.
#[derive(Debug, Clone, Default)]
pub struct ProfileOptions<'a> {
    /// optional binary or source target override.
    pub target: Option<&'a str>,
    /// optional input file or test directory path override.
    pub input: Option<&'a str>,
    /// optional snapshot name under which to save collected metrics.
    pub save: Option<&'a str>,
    /// optional baseline snapshot name to compare collected metrics against.
    pub diff: Option<&'a str>,
}

/// coordinates hardware performance profiling, cache analysis, and vectorization diagnostics.
pub struct Profiler;

impl Profiler {
    /// resolves the target binary, checks build instrumentation, and launches profiling.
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

    /// resolves the target binary, runs profiling, and optionally compares or persists snapshots.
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

    /// warns when profiling a debug or sanitizer-instrumented binary that can skew measurements.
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

    /// selects the input file or test directory from an override, test suite, or default `in.txt`.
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

    /// locates an assembly file for `llvm-mca` or warns when missing for an existing source file.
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

    /// runs the embedded Python profiling suite against `binary` using inferred build metadata.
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

    /// creates an owned runtime directory for one profiler script invocation.
    pub(super) fn profiler_script() -> Result<(TempDir, PathBuf)> {
        let runtime_dir = TempDir::create("profiler")?;
        let script_path = runtime_dir.path().join("profiler.py");
        Ok((runtime_dir, script_path))
    }

    /// materializes `profiler.py`, forwards build context environment variables, and collects metrics.
    fn run_context(
        binary: &Path,
        input: Option<&Path>,
        asm: Option<&Path>,
        source: Option<&Path>,
        compiler: Option<&Path>,
        context: &BuildContext,
    ) -> Result<BTreeMap<String, f64>> {
        let (_runtime_directory, script_path) = Self::profiler_script()?;

        bundle::materialize(&script_path)?;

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

        let metrics_result = match child.stdout.take() {
            Some(stdout) => protocol::stream_output(stdout),
            None => Ok(BTreeMap::new()),
        };

        let status = child.wait()?;
        if !status.success() {
            Self::report_failure(&mut child);
        }

        metrics_result.context("failed to collect profiler metrics")
    }

    /// appends `arg` to `cmd` when present, or `"none"` as a positional placeholder.
    fn push_arg(cmd: &mut Command, arg: Option<&Path>) {
        match arg {
            Some(path) => cmd.arg(path),
            None => cmd.arg("none"),
        };
    }

    /// prints the first line of `profiler.py` stderr when the subprocess exits unsuccessfully.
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
