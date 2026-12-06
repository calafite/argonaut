use argonaut::config::settings::{BuildConfig, ConfigManager, Configuration, ScaffoldConfig};
use argonaut::core::clean::{CleanOptions, Cleaner};
use argonaut::core::doctor::{Doctor, ToolStatus};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Monotonic counter ensuring unique temporary directory names across parallel tests.
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// RAII temporary workspace directory created under `std::env::temp_dir()` and removed on drop.
struct TempWorkspace {
    /// Filesystem path of the temporary workspace directory.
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
    /// Recursively removes the temporary workspace directory when the guard leaves scope.
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Populates a sample `.argo` cache directory under `base` with regenerable build files,
/// `.gitignore`, saved sample tests, and saved profile baselines.
fn seed_sample_cache(base: &Path) -> PathBuf {
    let argo = base.join(".argo");
    let tests_dir = argo.join("tests").join("a");
    let profiles_dir = argo.join("profiles").join("a");
    fs::create_dir_all(&tests_dir).expect("failed to create tests dir");
    fs::create_dir_all(&profiles_dir).expect("failed to create profiles dir");

    fs::write(argo.join(".gitignore"), "*\n").expect("failed to write .gitignore");
    fs::write(argo.join("a.out"), vec![0x7f, b'E', b'L', b'F', 1, 2, 3, 4])
        .expect("failed to write a.out");
    fs::write(argo.join("a.meta.json"), "{\"compiler\":\"g++\"}")
        .expect("failed to write a.meta.json");
    fs::write(argo.join("a.errors"), "warning: unused variable\n")
        .expect("failed to write a.errors");
    fs::write(argo.join("a.s"), "\t.text\n\tret\n").expect("failed to write a.s");
    fs::write(argo.join("tracer.py"), "import gdb\n").expect("failed to write tracer.py");
    fs::write(argo.join("profiler.py"), "import os\n").expect("failed to write profiler.py");
    fs::write(tests_dir.join("in_1.txt"), "1 2\n").expect("failed to write test input");
    fs::write(profiles_dir.join("base.json"), "{\"ipc\":1.5}\n")
        .expect("failed to write profile baseline");

    argo
}

/// Verifies `Doctor::collect_report` includes core toolchain checks and `Doctor::check_tool`
/// returns `ToolStatus::Missing` for nonexistent commands.
#[test]
fn doctor_reports_toolchain_and_missing_tool() {
    let report = Doctor::collect_report();
    let names: Vec<&str> = report.iter().map(|entry| entry.name.as_str()).collect();

    assert!(names.contains(&"g++"));
    assert!(names.contains(&"clang-format"));
    assert!(names.contains(&"gdb"));
    assert!(names.contains(&"c++filt"));
    assert!(names.contains(&"wl-copy"));
    assert!(names.contains(&"xclip"));

    let gpp = report
        .iter()
        .find(|entry| entry.name == "g++")
        .expect("g++ entry must be present");
    assert!(gpp.required);
    assert!(
        matches!(gpp.status, ToolStatus::Available { .. }),
        "expected g++ to be available in test environment"
    );

    let clang_format = report
        .iter()
        .find(|entry| entry.name == "clang-format")
        .expect("clang-format entry must be present");
    assert!(
        matches!(clang_format.status, ToolStatus::Available { .. }),
        "expected clang-format to be available in test environment"
    );

    assert_eq!(
        Doctor::check_tool("nonexistent_argonaut_tool_xyz"),
        ToolStatus::Missing
    );
}

/// Verifies default `Cleaner::clean_dir` removes regenerable build artifacts while preserving
/// saved test suites, profile baselines, and `.argo/.gitignore`.
#[test]
fn cleaner_default_mode_removes_build_artifacts_and_preserves_tests_and_profiles() {
    let workspace = TempWorkspace::new("argo_clean_default");
    let argo = seed_sample_cache(&workspace.path);

    let summary = Cleaner::clean_dir(&workspace.path, CleanOptions::default())
        .expect("default clean should succeed");

    assert_eq!(summary.caches_visited, 1);
    assert_eq!(summary.files_removed, 6);
    assert_eq!(summary.dirs_removed, 0);
    assert!(summary.bytes_freed > 0);

    assert!(!argo.join("a.out").exists());
    assert!(!argo.join("a.meta.json").exists());
    assert!(!argo.join("a.errors").exists());
    assert!(!argo.join("a.s").exists());
    assert!(!argo.join("tracer.py").exists());
    assert!(!argo.join("profiler.py").exists());

    assert!(argo.join(".gitignore").exists());
    assert!(argo.join("tests").join("a").join("in_1.txt").exists());
    assert!(argo.join("profiles").join("a").join("base.json").exists());
}

/// Verifies `--dry-run` reports non-zero removable counts and bytes without deleting files.
#[test]
fn cleaner_dry_run_preserves_all_files_while_reporting_counts() {
    let workspace = TempWorkspace::new("argo_clean_dry_run");
    let argo = seed_sample_cache(&workspace.path);

    let summary = Cleaner::clean_dir(
        &workspace.path,
        CleanOptions {
            all: false,
            recursive: false,
            dry_run: true,
        },
    )
    .expect("dry-run clean should succeed");

    assert_eq!(summary.caches_visited, 1);
    assert_eq!(summary.files_removed, 6);
    assert!(summary.bytes_freed > 0);

    assert!(argo.join("a.out").exists());
    assert!(argo.join("a.meta.json").exists());
    assert!(argo.join("a.errors").exists());
    assert!(argo.join("a.s").exists());
    assert!(argo.join("tracer.py").exists());
    assert!(argo.join("profiler.py").exists());
    assert!(argo.join("tests").join("a").join("in_1.txt").exists());
    assert!(argo.join("profiles").join("a").join("base.json").exists());
}

/// Verifies `--all` deletes the entire `.argo` directory including tests and profiles.
#[test]
fn cleaner_all_mode_removes_entire_cache_directory() {
    let workspace = TempWorkspace::new("argo_clean_all");
    let argo = seed_sample_cache(&workspace.path);

    let summary = Cleaner::clean_dir(
        &workspace.path,
        CleanOptions {
            all: true,
            recursive: false,
            dry_run: false,
        },
    )
    .expect("clean --all should succeed");

    assert_eq!(summary.caches_visited, 1);
    assert!(summary.files_removed >= 9);
    assert!(summary.dirs_removed >= 5);
    assert!(summary.bytes_freed > 0);
    assert!(!argo.exists());
}

/// Verifies default cleanup stops at immediate children whereas `--recursive` cleans nested
/// `contest/prob/.argo/` caches while skipping `.git` and `target`.
#[test]
fn cleaner_recursive_mode_cleans_nested_caches_while_default_skips_deep_trees() {
    let workspace = TempWorkspace::new("argo_clean_recursive");
    let immediate_argo = seed_sample_cache(&workspace.path.join("prob_a"));
    let nested_argo = seed_sample_cache(&workspace.path.join("contest").join("prob_b"));
    let git_argo = seed_sample_cache(&workspace.path.join(".git").join("hidden"));
    let target_argo = seed_sample_cache(&workspace.path.join("target").join("debug_cache"));

    let default_summary = Cleaner::clean_dir(&workspace.path, CleanOptions::default())
        .expect("default clean should succeed");
    assert_eq!(default_summary.caches_visited, 1);
    assert!(!immediate_argo.join("a.out").exists());
    assert!(nested_argo.join("a.out").exists());

    let recursive_summary = Cleaner::clean_dir(
        &workspace.path,
        CleanOptions {
            all: false,
            recursive: true,
            dry_run: false,
        },
    )
    .expect("recursive clean should succeed");
    assert_eq!(recursive_summary.caches_visited, 2);
    assert!(!nested_argo.join("a.out").exists());
    assert!(
        nested_argo
            .join("tests")
            .join("a")
            .join("in_1.txt")
            .exists()
    );
    assert!(git_argo.join("a.out").exists());
    assert!(target_argo.join("a.out").exists());
}

/// Verifies `Configuration` serializes to TOML and deserializes back identically, and
/// `ConfigManager::init_at` enforces overwrite protection unless `force` is `true`.
#[test]
fn config_round_trip_and_init_overwrite_guard() {
    let original = Configuration {
        scaffold: ScaffoldConfig {
            template_path: Some("~/templates/cp.cpp".to_string()),
            short_name: true,
        },
        build: BuildConfig {
            include_dirs: vec!["~/cplib/include".to_string()],
            compiler: "clang++".to_string(),
            std: 23,
            log_file: true,
            pch: true,
        },
    };

    let serialized = toml::to_string_pretty(&original).expect("config should serialize to TOML");
    let decoded: Configuration =
        toml::from_str(&serialized).expect("config should deserialize from TOML");
    assert_eq!(decoded, original);

    let workspace = TempWorkspace::new("argo_config_init");
    let config_path = workspace.path.join("nested").join("Config.toml");

    let created = ConfigManager::init_at(&config_path, false).expect("initial init should succeed");
    assert!(created);
    assert!(config_path.exists());

    fs::write(&config_path, "[build]\ncompiler = \"clang++\"\nstd = 23\n")
        .expect("failed to write custom config");

    let guard_err = ConfigManager::init_at(&config_path, false)
        .expect_err("init without --force must fail when Config.toml exists");
    assert!(guard_err.to_string().contains("--force"));

    let preserved = fs::read_to_string(&config_path).expect("failed to read preserved config");
    assert!(preserved.contains("clang++"));

    let overwritten =
        ConfigManager::init_at(&config_path, true).expect("init with --force should overwrite");
    assert!(overwritten);

    let reset_text = fs::read_to_string(&config_path).expect("failed to read overwritten config");
    let reset_cfg: Configuration =
        toml::from_str(&reset_text).expect("overwritten config must parse cleanly");
    assert_eq!(reset_cfg, Configuration::default());
}
