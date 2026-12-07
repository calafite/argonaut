use argonaut::cli::app::{Cli, Commands};
use argonaut::config::settings::Configuration;
use argonaut::core::profiler::{
    MetricDirection, ProfileOptions, ProfileSnapshot, Profiler, classify_metric_delta,
};
use argonaut::utils::paths::ProjectLayout;
use clap::Parser;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

/// Monotonic counter ensuring unique temporary workspace names across tests.
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// Mutex serializing tests that temporarily change the process working directory.
static CWD_MUTEX: Mutex<()> = Mutex::new(());

/// RAII temporary workspace directory created under `std::env::temp_dir()` and removed on drop.
struct TempWorkspace {
    /// Filesystem path to the temporary workspace directory.
    path: PathBuf,
}

impl TempWorkspace {
    /// Creates a uniquely named temporary directory prefixed with `prefix`.
    fn new(prefix: &str) -> Self {
        let pid = std::process::id();
        loop {
            let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let candidate = std::env::temp_dir().join(format!("{prefix}_{pid}_{seq}"));
            if !candidate.exists() {
                fs::create_dir_all(&candidate).expect("failed to create temporary test workspace");
                return Self { path: candidate };
            }
        }
    }
}

impl Drop for TempWorkspace {
    /// Recursively removes the temporary workspace directory on scope exit.
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// RAII guard switching the working directory to a temporary workspace and restoring it on drop.
struct CwdGuard {
    /// Working directory active prior to entering the guard.
    original_dir: PathBuf,
    /// Mutex guard held until the original working directory is restored.
    _lock: MutexGuard<'static, ()>,
}

impl CwdGuard {
    /// Acquires `CWD_MUTEX` and switches the process working directory to `target`.
    fn enter(target: &Path) -> Self {
        let lock = match CWD_MUTEX.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let original_dir = std::env::current_dir().expect("failed to read current directory");
        std::env::set_current_dir(target).expect("failed to switch current directory");
        Self {
            original_dir,
            _lock: lock,
        }
    }
}

impl Drop for CwdGuard {
    /// Restores the original working directory before releasing `CWD_MUTEX`.
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.original_dir);
    }
}

/// Verifies `ProjectLayout::profiles_dir` and `ProjectLayout::profile_snapshot` resolve expected paths.
#[test]
fn project_layout_resolves_profile_snapshot_paths() {
    let layout = ProjectLayout::new("/tmp/sample_problem");
    assert_eq!(
        layout.profiles_dir("solution"),
        PathBuf::from("/tmp/sample_problem/.argo/profiles/solution")
    );
    assert_eq!(
        layout.profile_snapshot("solution", "baseline"),
        PathBuf::from("/tmp/sample_problem/.argo/profiles/solution/baseline.json")
    );
}

/// Verifies `Profiler::save_snapshot` and `Profiler::load_snapshot` round-trip JSON payloads accurately.
#[test]
fn save_and_load_snapshot_round_trips_json() {
    let workspace = TempWorkspace::new("argo_prof_snap_rt");
    let layout = ProjectLayout::new(&workspace.path);
    let snap_path = layout.profile_snapshot("sol", "baseline");

    let mut metrics = BTreeMap::new();
    metrics.insert("cycles".to_string(), 123456.0);
    metrics.insert("ipc".to_string(), 1.85);
    metrics.insert("mca_hot_loop_rthroughput".to_string(), 0.5);
    metrics.insert("text_bytes".to_string(), 16384.0);

    let snapshot = ProfileSnapshot {
        name: "baseline".to_string(),
        timestamp_secs: 1_700_000_000,
        metrics,
    };

    Profiler::save_snapshot(&snap_path, &snapshot).expect("save_snapshot should succeed");
    assert!(snap_path.exists());

    let loaded = Profiler::load_snapshot(&snap_path).expect("load_snapshot should succeed");
    assert_eq!(loaded, snapshot);
}

/// Verifies `classify_metric_delta` distinguishes higher-is-better IPC metrics from lower-is-better metrics.
#[test]
fn classify_metric_delta_handles_directions_and_neutral_threshold() {
    assert_eq!(
        classify_metric_delta("ipc", 0.15),
        MetricDirection::Improved
    );
    assert_eq!(
        classify_metric_delta("ipc", -0.15),
        MetricDirection::Regressed
    );
    assert_eq!(
        classify_metric_delta("mca_ipc", 0.05),
        MetricDirection::Improved
    );
    assert_eq!(
        classify_metric_delta("mca_hot_loop_ipc", -0.05),
        MetricDirection::Regressed
    );

    assert_eq!(
        classify_metric_delta("cycles", -100.0),
        MetricDirection::Improved
    );
    assert_eq!(
        classify_metric_delta("cycles", 100.0),
        MetricDirection::Regressed
    );
    assert_eq!(
        classify_metric_delta("llc_miss_pct", -0.5),
        MetricDirection::Improved
    );
    assert_eq!(
        classify_metric_delta("mca_rthroughput", 0.25),
        MetricDirection::Regressed
    );
    assert_eq!(
        classify_metric_delta("text_bytes", -256.0),
        MetricDirection::Improved
    );
    assert_eq!(
        classify_metric_delta("text_bytes", 256.0),
        MetricDirection::Regressed
    );

    assert_eq!(
        classify_metric_delta("ipc", 1e-10),
        MetricDirection::Neutral
    );
    assert_eq!(
        classify_metric_delta("cycles", -1e-10),
        MetricDirection::Neutral
    );
    assert_eq!(
        Profiler::classify_metric_delta("cycles", 0.0),
        MetricDirection::Neutral
    );
}

/// Verifies `Profiler::execute_profile_with_options` rejects invalid snapshot names cleanly.
#[test]
fn execute_profile_with_options_rejects_invalid_snapshot_names() {
    let config = Configuration::default();

    let bad_save = ProfileOptions {
        target: None,
        input: None,
        save: Some("../bad"),
        diff: None,
    };
    let save_err = Profiler::execute_profile_with_options(bad_save, &config)
        .expect_err("invalid --save name must be rejected");
    assert!(
        save_err.to_string().contains("path separators"),
        "unexpected error for bad save name: {save_err}"
    );

    let bad_diff = ProfileOptions {
        target: None,
        input: None,
        save: None,
        diff: Some("../bad"),
    };
    let diff_err = Profiler::execute_profile_with_options(bad_diff, &config)
        .expect_err("invalid --diff name must be rejected");
    assert!(
        diff_err.to_string().contains("path separators"),
        "unexpected error for bad diff name: {diff_err}"
    );
}

/// Verifies `Profiler::execute_profile_with_options` fails cleanly when the `--diff` baseline is missing.
#[test]
fn execute_profile_with_options_rejects_missing_baseline_snapshot() {
    let workspace = TempWorkspace::new("argo_prof_missing_diff");
    let _cwd = CwdGuard::enter(&workspace.path);
    let layout = ProjectLayout::new(&workspace.path);
    fs::create_dir_all(layout.cache_dir()).expect("failed to create .argo dir");
    let binary = layout.binary("sol");
    fs::write(&binary, b"stub").expect("failed to write dummy binary");

    let config = Configuration::default();
    let options = ProfileOptions {
        target: Some("sol"),
        input: None,
        save: None,
        diff: Some("nonexistent"),
    };

    let err = Profiler::execute_profile_with_options(options, &config)
        .expect_err("missing baseline snapshot must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("nonexistent") && msg.contains("not found"),
        "unexpected error for missing baseline: {msg}"
    );
}

/// Verifies CLI argument parsing wires `argo profile --save <NAME> --diff <NAME>` properly.
#[test]
fn cli_parses_profile_save_and_diff_flags() {
    let cli = Cli::try_parse_from([
        "argo", "profile", "sol", "--save", "after", "--diff", "before",
    ])
    .expect("cli should parse profile --save and --diff flags");

    match cli.command {
        Commands::Profile(args) => {
            assert_eq!(args.target.as_deref(), Some("sol"));
            assert_eq!(args.save.as_deref(), Some("after"));
            assert_eq!(args.diff.as_deref(), Some("before"));
        }
        _ => panic!("expected Profile subcommand"),
    }
}

/// Verifies `parse_mca_output` and `run_mca` in `src/core/profiler.py` via `python3 -B`.
#[test]
fn python_profiler_parses_multi_region_mca_and_emits_structured_metrics() {
    let workspace = TempWorkspace::new("argo_prof_py_mca");
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let profiler_py = repo_root.join("src/core/profiler.py");
    let asm_path = workspace.path.join("regions.s");

    fs::write(
        &asm_path,
        concat!(
            "  # LLVM-MCA-BEGIN hot_loop\n",
            "  addl $1, %eax\n",
            "  # LLVM-MCA-END\n",
            "  # LLVM-MCA-BEGIN tail_loop\n",
            "  subl $1, %eax\n",
            "  # LLVM-MCA-END\n",
        ),
    )
    .expect("failed to write test assembly");

    let python_script = r##"
import contextlib
import importlib.util
import io
import shutil
import sys

profiler_path = sys.argv[1]
asm_path = sys.argv[2]

spec = importlib.util.spec_from_file_location("argo_profiler", profiler_path)
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)

multi_region_stdout = """
[0] Code Region - hot_loop

Iterations:        100
Instructions:      200
Total Cycles:      103
Total uOps:        200

Dispatch Width:    6
uOps Per Cycle:    1.94
IPC:               1.94
Block RThroughput: 0.5

[1] Code Region - tail_loop

Iterations:        100
Instructions:      100
Total Cycles:      150
Total uOps:        100

Dispatch Width:    6
uOps Per Cycle:    0.67
IPC:               0.67
Block RThroughput: 1.0
"""

parsed = mod.parse_mca_output(multi_region_stdout)
assert len(parsed) == 2, f"expected 2 regions, got {parsed}"
assert parsed[0][0] == "hot_loop", parsed[0]
assert parsed[0][1]["Total Cycles"] == 103.0
assert parsed[0][1]["Total uOps"] == 200.0
assert parsed[0][1]["IPC"] == 1.94
assert parsed[0][1]["Block RThroughput"] == 0.5
assert parsed[1][0] == "tail_loop", parsed[1]
assert parsed[1][1]["Total Cycles"] == 150.0
assert parsed[1][1]["Total uOps"] == 100.0
assert parsed[1][1]["IPC"] == 0.67
assert parsed[1][1]["Block RThroughput"] == 1.0

unnamed_stdout = """
[0] Code Region

Total Cycles:      42
Total uOps:        40
IPC:               0.95
Block RThroughput: 0.3
"""
unnamed = mod.parse_mca_output(unnamed_stdout)
assert len(unnamed) == 1 and unnamed[0][0] is None, unnamed
assert unnamed[0][1]["Total Cycles"] == 42.0

single_no_header = """
Total Cycles:      55
Total uOps:        50
IPC:               0.91
Block RThroughput: 0.4
"""
single = mod.parse_mca_output(single_no_header)
assert len(single) == 1 and single[0][0] is None, single
assert single[0][1]["IPC"] == 0.91

if shutil.which("llvm-mca") is not None:
    buf = io.StringIO()
    with contextlib.redirect_stdout(buf):
        mod.run_mca(asm_path)
    out = buf.getvalue()
    assert "@@ARGO_STAT@@[hot_loop]" in out, out
    assert "@@ARGO_STAT@@[tail_loop]" in out, out
    assert "@@ARGO_METRIC@@mca_cycles@@" in out, out
    assert "@@ARGO_METRIC@@mca_ipc@@" in out, out
    assert "@@ARGO_METRIC@@mca_rthroughput@@" in out, out
    assert "@@ARGO_METRIC@@mca_hot_loop_cycles@@" in out, out
    assert "@@ARGO_METRIC@@mca_tail_loop_cycles@@" in out, out
"##;

    let output = Command::new("python3")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .arg("-B")
        .arg("-c")
        .arg(python_script)
        .arg(&profiler_py)
        .arg(&asm_path)
        .output()
        .expect("failed to execute python3 MCA unit check");

    assert!(
        output.status.success(),
        "python3 MCA check failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
