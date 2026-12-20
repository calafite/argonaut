// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-20
/// shared integration fixtures for workspace and cleanup flows.
mod common;

use argonaut::bundler::{BundleStrategyKind, MinifyLevel};
use argonaut::config::settings::{
    BuildConfig, BundleConfig, ConfigManager, Configuration, ScaffoldConfig,
};
use argonaut::core::clean::{CleanOptions, Cleaner};
use argonaut::core::doctor::{Doctor, ToolStatus};
use common::TempWorkspace;
use std::fs;
use std::path::{Path, PathBuf};

/// populates a sample `.argo` cache directory under `base` with regenerable build files,
/// `.gitignore`, saved sample tests, and saved profile baselines.
fn seed_cache(base: &Path) -> PathBuf {
    let cache_dir = base.join(".argo");
    let tests_dir = cache_dir.join("tests").join("a");
    let profiles_dir = cache_dir.join("profiles").join("a");
    fs::create_dir_all(&tests_dir).expect("failed to create tests dir");
    fs::create_dir_all(&profiles_dir).expect("failed to create profiles dir");

    fs::write(cache_dir.join(".gitignore"), "*\n").expect("failed to write .gitignore");
    fs::write(
        cache_dir.join("a.out"),
        vec![0x7f, b'E', b'L', b'F', 1, 2, 3, 4],
    )
    .expect("failed to write a.out");
    fs::write(cache_dir.join("a.meta.json"), "{\"compiler\":\"g++\"}")
        .expect("failed to write a.meta.json");
    fs::write(cache_dir.join("a.errors"), "warning: unused variable\n")
        .expect("failed to write a.errors");
    fs::write(cache_dir.join("a.s"), "\t.text\n\tret\n").expect("failed to write a.s");
    fs::write(cache_dir.join("tracer.py"), "import gdb\n").expect("failed to write tracer.py");
    fs::write(cache_dir.join("profiler.py"), "import os\n").expect("failed to write profiler.py");
    fs::write(tests_dir.join("in_1.txt"), "1 2\n").expect("failed to write test input");
    fs::write(profiles_dir.join("base.json"), "{\"ipc\":1.5}\n")
        .expect("failed to write profile baseline");

    cache_dir
}

/// verifies `Doctor::collect_report` includes core toolchain checks and `Doctor::check_tool`
/// returns `ToolStatus::Missing` for nonexistent commands.
#[test]
fn doctor_report() {
    let report = Doctor::collect_report();
    let names: Vec<&str> = report.iter().map(|entry| entry.name.as_str()).collect();

    assert!(names.contains(&"g++"));
    assert!(names.contains(&"clang-format"));
    assert!(names.contains(&"gdb"));
    assert!(names.contains(&"c++filt"));
    assert!(names.contains(&"wl-copy"));
    assert!(names.contains(&"xclip"));

    let compiler_check = report
        .iter()
        .find(|entry| entry.name == "g++")
        .expect("g++ entry must be present");
    assert!(compiler_check.required);
    assert!(
        matches!(compiler_check.status, ToolStatus::Available { .. }),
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

/// verifies default `Cleaner::clean_dir` removes regenerable build artifacts while preserving
/// saved test suites, profile baselines, and `.argo/.gitignore`.
#[test]
fn build_cleanup() {
    let workspace = TempWorkspace::new("argo_clean_default");
    let cache_dir = seed_cache(&workspace.path);

    let summary = Cleaner::clean_dir(&workspace.path, CleanOptions::default())
        .expect("default clean should succeed");

    assert_eq!(summary.caches_visited, 1);
    assert_eq!(summary.files_removed, 6);
    assert_eq!(summary.dirs_removed, 0);
    assert!(summary.bytes_freed > 0);

    assert!(!cache_dir.join("a.out").exists());
    assert!(!cache_dir.join("a.meta.json").exists());
    assert!(!cache_dir.join("a.errors").exists());
    assert!(!cache_dir.join("a.s").exists());
    assert!(!cache_dir.join("tracer.py").exists());
    assert!(!cache_dir.join("profiler.py").exists());

    assert!(cache_dir.join(".gitignore").exists());
    assert!(cache_dir.join("tests").join("a").join("in_1.txt").exists());
    assert!(
        cache_dir
            .join("profiles")
            .join("a")
            .join("base.json")
            .exists()
    );
}

/// verifies `--dry-run` reports non-zero removable counts and bytes without deleting files.
#[test]
fn dry_run() {
    let workspace = TempWorkspace::new("argo_clean_dry_run");
    let cache_dir = seed_cache(&workspace.path);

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

    assert!(cache_dir.join("a.out").exists());
    assert!(cache_dir.join("a.meta.json").exists());
    assert!(cache_dir.join("a.errors").exists());
    assert!(cache_dir.join("a.s").exists());
    assert!(cache_dir.join("tracer.py").exists());
    assert!(cache_dir.join("profiler.py").exists());
    assert!(cache_dir.join("tests").join("a").join("in_1.txt").exists());
    assert!(
        cache_dir
            .join("profiles")
            .join("a")
            .join("base.json")
            .exists()
    );
}

/// verifies `--all` deletes the entire `.argo` directory including tests and profiles.
#[test]
fn all_cleanup() {
    let workspace = TempWorkspace::new("argo_clean_all");
    let cache_dir = seed_cache(&workspace.path);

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
    assert!(!cache_dir.exists());
}

/// verifies default cleanup stops at immediate children whereas `--recursive` cleans nested
/// `contest/prob/.argo/` caches while skipping `.git` and `target`.
#[test]
fn recursive_cleanup() {
    let workspace = TempWorkspace::new("argo_clean_recursive");
    let immediate_cache = seed_cache(&workspace.path.join("prob_a"));
    let nested_cache = seed_cache(&workspace.path.join("contest").join("prob_b"));
    let git_cache = seed_cache(&workspace.path.join(".git").join("hidden"));
    let target_cache = seed_cache(&workspace.path.join("target").join("debug_cache"));

    let default_summary = Cleaner::clean_dir(&workspace.path, CleanOptions::default())
        .expect("default clean should succeed");
    assert_eq!(default_summary.caches_visited, 1);
    assert!(!immediate_cache.join("a.out").exists());
    assert!(nested_cache.join("a.out").exists());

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
    assert!(!nested_cache.join("a.out").exists());
    assert!(
        nested_cache
            .join("tests")
            .join("a")
            .join("in_1.txt")
            .exists()
    );
    assert!(git_cache.join("a.out").exists());
    assert!(target_cache.join("a.out").exists());
}

/// verifies `Configuration` serializes to TOML and deserializes back identically, and
/// configuration initialization enforces overwrite protection unless forced.
#[test]
fn config_setup() {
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
        bundle: BundleConfig {
            strategy: BundleStrategyKind::Auto,
            strip_local: true,
            minify_level: MinifyLevel::Aggressive,
            clang_compiler: Some("clang++-18".to_string()),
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

    let guard_error = ConfigManager::init_at(&config_path, false)
        .expect_err("init without --force must fail when Config.toml exists");
    assert!(guard_error.to_string().contains("--force"));

    let preserved = fs::read_to_string(&config_path).expect("failed to read preserved config");
    assert!(preserved.contains("clang++"));

    let overwritten =
        ConfigManager::init_at(&config_path, true).expect("init with --force should overwrite");
    assert!(overwritten);

    let reset_text = fs::read_to_string(&config_path).expect("failed to read overwritten config");
    let reset_config: Configuration =
        toml::from_str(&reset_text).expect("overwritten config must parse cleanly");
    assert_eq!(reset_config, Configuration::default());
}
