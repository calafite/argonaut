use argonaut::config::settings::{BuildConfig, Configuration, ScaffoldConfig};
use argonaut::core::compdb::{CompDb, CompileCommandEntry};
use argonaut::core::compiler::BuildArguments;
use argonaut::core::pch::PchManager;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

/// Monotonic counter ensuring unique temporary directory names across parallel integration tests.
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

/// Checks whether `g++` is installed and can preprocess `<bits/stdc++.h>` on this host.
fn gcc_has_bits_stdc() -> bool {
    let mut command = Command::new("g++");
    command
        .args(["-E", "-x", "c++", "-", "-o", "/dev/null"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(_) => return false,
    };

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"#include <bits/stdc++.h>\n");
        drop(stdin);
    }

    match child.wait() {
        Ok(status) => status.success(),
        Err(_) => false,
    }
}

/// Verifies `PchManager::uses_bits_stdc` detects `<bits/stdc++.h>` directives with arbitrary whitespace
/// while rejecting comments, unrelated headers, and missing files.
#[test]
fn uses_bits_stdc_handles_true_false_and_whitespace() {
    let workspace = TempWorkspace::new("argo_pch_detect");

    let standard = workspace.path.join("standard.cpp");
    fs::write(&standard, "#include <bits/stdc++.h>\nint main() {}\n")
        .expect("failed to write standard.cpp");
    assert!(PchManager::uses_bits_stdc(&standard));

    let spaced = workspace.path.join("spaced.cpp");
    fs::write(
        &spaced,
        "   #   include   <bits/stdc++.h> // fast\nint main() {}\n",
    )
    .expect("failed to write spaced.cpp");
    assert!(PchManager::uses_bits_stdc(&spaced));

    let compact = workspace.path.join("compact.cpp");
    fs::write(&compact, "#include<bits/stdc++.h>\nint main() {}\n")
        .expect("failed to write compact.cpp");
    assert!(PchManager::uses_bits_stdc(&compact));

    let commented = workspace.path.join("commented.cpp");
    fs::write(
        &commented,
        "// #include <bits/stdc++.h>\n#include <iostream>\nint main() {}\n",
    )
    .expect("failed to write commented.cpp");
    assert!(!PchManager::uses_bits_stdc(&commented));

    let plain = workspace.path.join("plain.cpp");
    fs::write(&plain, "#include <vector>\nint main() {}\n").expect("failed to write plain.cpp");
    assert!(!PchManager::uses_bits_stdc(&plain));

    let missing = workspace.path.join("does_not_exist.cpp");
    assert!(!PchManager::uses_bits_stdc(&missing));
}

/// Verifies `PchManager::cache_key` is deterministic and diverges when compiler, version, standard,
/// mode, debug, or sanitizer inputs change.
#[test]
fn cache_key_is_deterministic_and_diverges_across_inputs() {
    let base = PchManager::cache_key("g++", "g++ (GCC) 14.2.1", 20, "", false, false);
    let repeat = PchManager::cache_key("g++", "g++ (GCC) 14.2.1", 20, "", false, false);

    assert_eq!(base, repeat);
    assert_eq!(base.len(), 16);
    assert!(base.chars().all(|ch| ch.is_ascii_hexdigit()));

    let diff_compiler = PchManager::cache_key("clang++", "g++ (GCC) 14.2.1", 20, "", false, false);
    let diff_version = PchManager::cache_key("g++", "g++ (GCC) 13.3.0", 20, "", false, false);
    let diff_std = PchManager::cache_key("g++", "g++ (GCC) 14.2.1", 23, "", false, false);
    let diff_mode = PchManager::cache_key("g++", "g++ (GCC) 14.2.1", 20, "o3", false, false);
    let diff_debug = PchManager::cache_key("g++", "g++ (GCC) 14.2.1", 20, "", true, false);
    let diff_sanitizers = PchManager::cache_key("g++", "g++ (GCC) 14.2.1", 20, "", true, true);

    assert_ne!(base, diff_compiler);
    assert_ne!(base, diff_version);
    assert_ne!(base, diff_std);
    assert_ne!(base, diff_mode);
    assert_ne!(base, diff_debug);
    assert_ne!(diff_debug, diff_sanitizers);
}

/// Verifies `PchManager::prepare` builds a GCC `.gch` precompiled header inside an isolated cache root,
/// reuses it on subsequent calls, passes `g++ -H` (`! .../bits/stdc++.h.gch`), and produces a working binary.
#[test]
fn gcc_pch_builds_reuses_and_passes_header_trace() {
    if !gcc_has_bits_stdc() {
        return;
    }

    let workspace = TempWorkspace::new("argo_pch_gcc");
    let cache_root = workspace.path.join("cache");
    let source = workspace.path.join("solution.cpp");
    let binary = workspace.path.join("solution.out");

    fs::write(
        &source,
        "#include <bits/stdc++.h>\nint main() {\n    std::cout << \"pch-ok\\n\";\n    return 0;\n}\n",
    )
    .expect("failed to write solution.cpp");

    let args = BuildArguments::new()
        .file(&source)
        .cmd("g++")
        .std(20)
        .mode("")
        .debug(false)
        .pch(true);
    assert!(args.pch);

    let flags = PchManager::prepare(&args, false, Some(&cache_root))
        .expect("expected GCC PCH preparation to succeed");
    assert_eq!(flags.len(), 2);
    assert_eq!(flags[0], "-I");

    let pch_dir = PathBuf::from(&flags[1]);
    let gch_path = pch_dir.join("bits").join("stdc++.h.gch");
    assert!(gch_path.is_file(), "expected .gch file to be created");
    assert!(
        pch_dir.join("argo_bits.hpp").is_file(),
        "expected wrapper header to be created"
    );

    let first_mtime = fs::metadata(&gch_path)
        .and_then(|meta| meta.modified())
        .expect("failed to read .gch mtime");

    let reused_flags = PchManager::prepare(&args, false, Some(&cache_root))
        .expect("expected cached GCC PCH preparation to succeed");
    assert_eq!(reused_flags, flags);

    let second_mtime = fs::metadata(&gch_path)
        .and_then(|meta| meta.modified())
        .expect("failed to read .gch mtime on reuse");
    assert_eq!(first_mtime, second_mtime);

    let compile_output = Command::new("g++")
        .arg("-H")
        .arg("-Winvalid-pch")
        .arg("-std=c++20")
        .args(["-Wall", "-Wextra", "-Wshadow", "-DLOCAL", "-O2"])
        .args(&flags)
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .output()
        .expect("failed to invoke g++ with PCH");

    assert!(
        compile_output.status.success(),
        "g++ failed with PCH: {}",
        String::from_utf8_lossy(&compile_output.stderr)
    );

    let stderr = String::from_utf8_lossy(&compile_output.stderr);
    let expected_marker = format!("! {}", gch_path.display());
    assert!(
        stderr
            .lines()
            .any(|line| line.trim() == expected_marker || line.contains("bits/stdc++.h.gch")),
        "expected g++ -H output to report '! .../bits/stdc++.h.gch', got:\n{stderr}"
    );

    let run_output = Command::new(&binary)
        .output()
        .expect("failed to execute compiled binary");
    assert!(run_output.status.success());
    assert_eq!(String::from_utf8_lossy(&run_output.stdout), "pch-ok\n");
}

/// Verifies `PchManager::prepare` falls back gracefully by returning `None` when the compiler fails.
#[test]
fn pch_prepare_falls_back_cleanly_on_missing_compiler() {
    let workspace = TempWorkspace::new("argo_pch_fallback");
    let cache_root = workspace.path.join("cache");
    let source = workspace.path.join("main.cpp");
    fs::write(&source, "#include <bits/stdc++.h>\nint main() {}\n")
        .expect("failed to write main.cpp");

    let args = BuildArguments::new()
        .file(&source)
        .cmd("nonexistent_argonaut_compiler_xyz")
        .std(20);

    assert_eq!(PchManager::prepare(&args, false, Some(&cache_root)), None);
}

/// Verifies `CompDb::generate` skips `.git`, `.argo`, and `target`, discovers nested `.cpp` files,
/// and writes valid JSON round-tripping to `Vec<CompileCommandEntry>` with `-std=c++20` and `-DLOCAL`.
#[test]
fn compdb_generate_skips_ignored_dirs_and_round_trips_json() {
    let workspace = TempWorkspace::new("argo_compdb");
    let root = &workspace.path;

    let nested = root.join("contests").join("round_900");
    let include_dir = root.join("include");
    let git_dir = root.join(".git");
    let argo_dir = root.join(".argo");
    let target_dir = root.join("target").join("debug");

    fs::create_dir_all(&nested).expect("failed to create nested dir");
    fs::create_dir_all(&include_dir).expect("failed to create include dir");
    fs::create_dir_all(&git_dir).expect("failed to create .git dir");
    fs::create_dir_all(&argo_dir).expect("failed to create .argo dir");
    fs::create_dir_all(&target_dir).expect("failed to create target dir");

    let root_cpp = root.join("a.cpp");
    let nested_cpp = nested.join("b.cpp");
    fs::write(&root_cpp, "int main() {}\n").expect("failed to write a.cpp");
    fs::write(&nested_cpp, "int main() {}\n").expect("failed to write b.cpp");
    fs::write(root.join("notes.txt"), "ignore\n").expect("failed to write notes.txt");
    fs::write(git_dir.join("ignored_git.cpp"), "int main() {}\n")
        .expect("failed to write .git cpp");
    fs::write(argo_dir.join("ignored_argo.cpp"), "int main() {}\n")
        .expect("failed to write .argo cpp");
    fs::write(target_dir.join("ignored_target.cpp"), "int main() {}\n")
        .expect("failed to write target cpp");

    let config = Configuration {
        scaffold: ScaffoldConfig::default(),
        build: BuildConfig {
            include_dirs: vec![include_dir.to_string_lossy().into_owned()],
            compiler: "g++".to_string(),
            std: 20,
            log_file: false,
            pch: false,
        },
    };

    let entries = CompDb::generate(root, None, &config).expect("compdb generation should succeed");
    assert_eq!(entries.len(), 2);

    let compdb_path = root.join("compile_commands.json");
    assert!(compdb_path.is_file());

    let raw_json = fs::read_to_string(&compdb_path).expect("failed to read compile_commands.json");
    let parsed: Vec<CompileCommandEntry> =
        serde_json::from_str(&raw_json).expect("compile_commands.json must deserialize cleanly");
    assert_eq!(parsed, entries);

    let canonical_root = root
        .canonicalize()
        .unwrap_or_else(|_| root.to_path_buf())
        .to_string_lossy()
        .into_owned();
    let expected_files = vec![
        root_cpp
            .canonicalize()
            .unwrap_or_else(|_| root_cpp.clone())
            .to_string_lossy()
            .into_owned(),
        nested_cpp
            .canonicalize()
            .unwrap_or_else(|_| nested_cpp.clone())
            .to_string_lossy()
            .into_owned(),
    ];

    let parsed_files: Vec<String> = parsed.iter().map(|entry| entry.file.clone()).collect();
    for expected in expected_files {
        assert!(parsed_files.contains(&expected));
    }
    assert!(
        parsed
            .iter()
            .all(|entry| !entry.file.contains("ignored_git")
                && !entry.file.contains("ignored_argo")
                && !entry.file.contains("ignored_target"))
    );

    let canonical_include = include_dir
        .canonicalize()
        .unwrap_or(include_dir)
        .to_string_lossy()
        .into_owned();

    for entry in &parsed {
        assert_eq!(entry.directory, canonical_root);
        assert_eq!(entry.arguments[0], "g++");
        assert!(entry.arguments.contains(&"-std=c++20".to_string()));
        assert!(entry.arguments.contains(&"-Wall".to_string()));
        assert!(entry.arguments.contains(&"-Wextra".to_string()));
        assert!(entry.arguments.contains(&"-Wshadow".to_string()));
        assert!(entry.arguments.contains(&"-DLOCAL".to_string()));
        assert!(entry.arguments.contains(&"-O2".to_string()));
        assert!(entry.arguments.contains(&canonical_include));
        assert_eq!(
            entry.arguments.get(entry.arguments.len() - 2),
            Some(&"-c".to_string())
        );
        assert_eq!(entry.arguments.last(), Some(&entry.file));
    }

    let custom_out = root.join("build").join("custom_compdb.json");
    let custom_entries =
        CompDb::generate(root, Some(&custom_out), &config).expect("custom out should succeed");
    assert_eq!(custom_entries, parsed);
    assert!(Path::new(&custom_out).is_file());
}
