use crate::config::settings::Configuration;
use crate::core::compiler::{BuildMetadata, Compiler};
use crate::core::runner::Runner;
use crate::utils::paths::{PathUtilities, ProjectLayout};
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use colored::Colorize;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};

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

/// Coordinates hardware performance profiling, cache analysis, and vectorization diagnostics.
pub struct Profiler;

impl Profiler {
    /// Resolves the target binary, checks build instrumentation, and launches profiling.
    pub fn execute_profile(
        target: Option<&str>,
        input_override: Option<&str>,
        config: &Configuration,
    ) -> Result<()> {
        let (binary, display) = Compiler::resolve_test_target(target)?;
        Ui::section("Profiler Configuration");
        Ui::meta("target", display);

        let build_meta = Compiler::read_build_meta(&binary);
        Self::warn_if_instrumented(&binary, build_meta.as_ref());

        let stem = binary.file_stem().unwrap_or_default().to_string_lossy();
        let layout = ProjectLayout::from_binary(&binary);

        let source_file = match &build_meta {
            Some(meta) if meta.source_path.exists() => meta.source_path.clone(),
            _ => layout.source_file(&stem),
        };

        let input_path = Self::resolve_input_path(&layout, &stem, input_override);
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

        Self::profile_with_context(
            &binary,
            input_path.as_deref(),
            asm_file.as_deref(),
            source_file_arg,
            Some(Path::new(compiler_cmd)),
            &context,
        )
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
        Self::profile_with_context(binary, input, asm, source, compiler, &context)
    }

    /// Materializes `profiler.py`, forwards build context environment variables, and streams output.
    fn profile_with_context(
        binary: &Path,
        input: Option<&Path>,
        asm: Option<&Path>,
        source: Option<&Path>,
        compiler: Option<&Path>,
        context: &ProfileBuildContext,
    ) -> Result<()> {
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

        if let Some(stdout) = child.stdout.take() {
            Self::stream_profiler_output(stdout);
        }

        let status = child.wait()?;
        if !status.success() {
            Self::report_child_failure(&mut child);
        }

        Ok(())
    }

    /// Appends `arg` to `cmd` when present, or `"none"` as a positional placeholder.
    fn push_optional_arg(cmd: &mut Command, arg: Option<&Path>) {
        match arg {
            Some(path) => cmd.arg(path),
            None => cmd.arg("none"),
        };
    }

    /// Parses protocol-prefixed lines from `profiler.py` stdout and renders them via `Ui`.
    fn stream_profiler_output(stdout: ChildStdout) {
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
            }
        }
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
}
