// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19
//! snapshot persistence, metric trends, and command-line integration tests.

mod common;

use argonaut::cli::app::{Cli, Commands};
use argonaut::config::settings::Configuration;
use argonaut::core::profiler::{
    MetricTrend, ProfileOptions, ProfileSnapshot, Profiler, classify_delta,
};
use argonaut::utils::paths::ProjectLayout;
use clap::Parser;
use common::{CwdGuard, TempWorkspace};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// check expected workspace paths for profile snapshots.
#[test]
fn layout_paths() {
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

/// verify JSON save and load operations preserve the complete snapshot.
#[test]
fn snapshot_roundtrip() {
    let workspace = TempWorkspace::new("argo_prof_snap_rt");
    let layout = ProjectLayout::new(&workspace.path);
    let snapshot_path = layout.profile_snapshot("sol", "baseline");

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

    Profiler::save_snapshot(&snapshot_path, &snapshot).expect("save_snapshot should succeed");
    assert!(snapshot_path.exists());

    let loaded = Profiler::load_snapshot(&snapshot_path).expect("load_snapshot should succeed");
    assert_eq!(loaded, snapshot);
}

/// check higher-is-better IPC metrics and lower-is-better metrics across thresholds.
#[test]
fn metric_trends() {
    assert_eq!(classify_delta("ipc", 0.15), MetricTrend::Improved);
    assert_eq!(classify_delta("ipc", -0.15), MetricTrend::Regressed);
    assert_eq!(classify_delta("mca_ipc", 0.05), MetricTrend::Improved);
    assert_eq!(
        classify_delta("mca_hot_loop_ipc", -0.05),
        MetricTrend::Regressed
    );

    assert_eq!(classify_delta("cycles", -100.0), MetricTrend::Improved);
    assert_eq!(classify_delta("cycles", 100.0), MetricTrend::Regressed);
    assert_eq!(classify_delta("llc_miss_pct", -0.5), MetricTrend::Improved);
    assert_eq!(
        classify_delta("mca_rthroughput", 0.25),
        MetricTrend::Regressed
    );
    assert_eq!(classify_delta("text_bytes", -256.0), MetricTrend::Improved);
    assert_eq!(classify_delta("text_bytes", 256.0), MetricTrend::Regressed);

    assert_eq!(classify_delta("ipc", 1e-10), MetricTrend::Neutral);
    assert_eq!(classify_delta("cycles", -1e-10), MetricTrend::Neutral);
    assert_eq!(
        Profiler::classify_delta("cycles", 0.0),
        MetricTrend::Neutral
    );
}

/// reject invalid save and diff names before profile execution.
#[test]
fn invalid_names() {
    let config = Configuration::default();

    let invalid_save = ProfileOptions {
        target: None,
        input: None,
        save: Some("../bad"),
        diff: None,
    };
    let save_error = Profiler::profile_with(invalid_save, &config)
        .expect_err("invalid --save name must be rejected");
    assert!(
        save_error.to_string().contains("path separators"),
        "unexpected error for bad save name: {save_error}"
    );

    let invalid_diff = ProfileOptions {
        target: None,
        input: None,
        save: None,
        diff: Some("../bad"),
    };
    let diff_error = Profiler::profile_with(invalid_diff, &config)
        .expect_err("invalid --diff name must be rejected");
    assert!(
        diff_error.to_string().contains("path separators"),
        "unexpected error for bad diff name: {diff_error}"
    );
}

/// report a clear error when the requested baseline is absent.
#[test]
fn missing_baseline() {
    let workspace = TempWorkspace::new("argo_prof_missing_diff");
    let _working_directory = CwdGuard::enter(&workspace.path);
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

    let profile_error =
        Profiler::profile_with(options, &config).expect_err("missing baseline snapshot must fail");
    let error_text = profile_error.to_string();
    assert!(
        error_text.contains("nonexistent") && error_text.contains("not found"),
        "unexpected error for missing baseline: {error_text}"
    );
}

/// check CLI parsing preserves save and diff option values.
#[test]
fn profile_flags() {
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

/// exercise multi-region MCA parsing and metric emission through Python.
#[test]
fn mca_regions() {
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
profiler = importlib.util.module_from_spec(spec)
spec.loader.exec_module(profiler)

multi_stdout = """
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

parsed = profiler.parse_mca(multi_stdout)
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
unnamed = profiler.parse_mca(unnamed_stdout)
assert len(unnamed) == 1 and unnamed[0][0] is None, unnamed
assert unnamed[0][1]["Total Cycles"] == 42.0

single_stdout = """
Total Cycles:      55
Total uOps:        50
IPC:               0.91
Block RThroughput: 0.4
"""
single = profiler.parse_mca(single_stdout)
assert len(single) == 1 and single[0][0] is None, single
assert single[0][1]["IPC"] == 0.91

if shutil.which("llvm-mca") is not None:
    output_buffer = io.StringIO()
    with contextlib.redirect_stdout(output_buffer):
        profiler.run_mca(asm_path)
    output_text = output_buffer.getvalue()
    assert "@@ARGO_STAT@@[hot_loop]" in output_text, output_text
    assert "@@ARGO_STAT@@[tail_loop]" in output_text, output_text
    assert "@@ARGO_METRIC@@mca_cycles@@" in output_text, output_text
    assert "@@ARGO_METRIC@@mca_ipc@@" in output_text, output_text
    assert "@@ARGO_METRIC@@mca_rthroughput@@" in output_text, output_text
    assert "@@ARGO_METRIC@@mca_hot_loop_cycles@@" in output_text, output_text
    assert "@@ARGO_METRIC@@mca_tail_loop_cycles@@" in output_text, output_text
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
