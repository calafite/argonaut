use argonaut::cli::app::{CaseSubcommand, Cli, Commands};
use argonaut::config::settings::Configuration;
use argonaut::core::cases::CaseManager;
use argonaut::core::compiler::{BuildArguments, Compiler};
use argonaut::core::runner::{Runner, RunnerFlags};
use argonaut::core::tester::{SuiteSummary, TestOptions, Tester};
use argonaut::utils::paths::ProjectLayout;
use clap::Parser;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, UNIX_EPOCH};

/// Monotonic counter ensuring unique temporary workspace paths across concurrent tests.
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// Process-wide mutex serializing tests that temporarily change the working directory.
static CWD_MUTEX: Mutex<()> = Mutex::new(());

/// RAII temporary directory created under `std::env::temp_dir()` and removed on drop.
struct TempWorkspace {
    /// Filesystem path of the temporary workspace directory.
    path: PathBuf,
}

impl TempWorkspace {
    /// Creates a uniquely named temporary workspace directory prefixed with `prefix`.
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

/// Writes `source` to `<dir>/<stem>.cpp`, compiles it with `g++` C++20, and returns `(source_path, binary_path, tests_dir)`.
fn compile_cpp_solution(dir: &Path, stem: &str, source: &str) -> (PathBuf, PathBuf, PathBuf) {
    let source_path = dir.join(format!("{stem}.cpp"));
    fs::write(&source_path, source).expect("failed to write C++ solution");
    let args = BuildArguments::new()
        .file(&source_path)
        .cmd("g++")
        .std(20)
        .debug(false);
    let binary = Compiler::build(args).expect("C++ compilation should succeed");
    let tests_dir = ProjectLayout::from_binary(&binary).tests_dir(stem);
    fs::create_dir_all(&tests_dir).expect("failed to create tests directory");
    (source_path, binary, tests_dir)
}

/// Verifies `Tester::validate_output_with_options` handles absolute/relative `--eps`, non-numeric
/// mismatches, `NaN` failures, and `--ignore-case` comparisons.
#[test]
fn validate_output_handles_eps_and_ignore_case() {
    let eps_opts = TestOptions {
        eps: Some(1e-6),
        ..TestOptions::default()
    };

    assert!(Tester::validate_output_with_options(
        "0.0000005",
        "0.0",
        &eps_opts
    ));
    assert!(!Tester::validate_output_with_options(
        "0.00001", "0.0", &eps_opts
    ));

    assert!(Tester::validate_output_with_options(
        "1000000.5",
        "1000000.0",
        &eps_opts
    ));
    assert!(!Tester::validate_output_with_options(
        "1000002.0",
        "1000000.0",
        &eps_opts
    ));

    assert!(!Tester::validate_output_with_options(
        "abc", "1.0", &eps_opts
    ));
    assert!(!Tester::validate_output_with_options(
        "NaN", "0.0", &eps_opts
    ));
    assert!(!Tester::validate_output_with_options(
        "inf", "1e100", &eps_opts
    ));
    assert!(!Tester::validate_output_with_options(
        "1.0 2.0", "1.0", &eps_opts
    ));

    let case_opts = TestOptions {
        ignore_case: true,
        ..TestOptions::default()
    };
    assert!(Tester::validate_output_with_options(
        "yEs  nO", "YES no", &case_opts
    ));
    assert!(!Tester::validate_output_with_options(
        "yEs",
        "YES",
        &TestOptions::default()
    ));

    let combined = TestOptions {
        eps: Some(1e-5),
        ignore_case: true,
        ..TestOptions::default()
    };
    assert!(Tester::validate_output_with_options(
        "OK 3.141592",
        "ok 3.14159",
        &combined
    ));
}

/// Verifies custom `.cpp` checker compilation and execution accepts distinct valid permutations
/// summing to the target and rejects an invalid sum with `WA`.
#[test]
fn custom_cpp_checker_accepts_valid_permutations_and_rejects_invalid_sum() {
    let workspace = TempWorkspace::new("argo_custom_checker");

    let solution_src = concat!(
        "#include <iostream>\n",
        "int main() {\n",
        "    int target;\n",
        "    if (!(std::cin >> target)) return 1;\n",
        "    if (target == 10) {\n",
        "        std::cout << \"4 6\\n\";\n",
        "    } else if (target == 7) {\n",
        "        std::cout << \"5 2\\n\";\n",
        "    } else {\n",
        "        std::cout << \"1 1\\n\";\n",
        "    }\n",
        "    return 0;\n",
        "}\n",
    );
    let (_, binary, tests_dir) = compile_cpp_solution(&workspace.path, "perm_sol", solution_src);

    fs::write(tests_dir.join("in_1.txt"), "10\n").expect("write in_1");
    fs::write(tests_dir.join("out_1.txt"), "6 4\n").expect("write out_1");
    fs::write(tests_dir.join("in_2.txt"), "7\n").expect("write in_2");
    fs::write(tests_dir.join("out_2.txt"), "2 5\n").expect("write out_2");
    fs::write(tests_dir.join("in_3.txt"), "9\n").expect("write in_3");
    fs::write(tests_dir.join("out_3.txt"), "4 5\n").expect("write out_3");

    let checker_src = concat!(
        "#include <fstream>\n",
        "#include <iostream>\n",
        "int main(int argc, char** argv) {\n",
        "    if (argc < 4) return 2;\n",
        "    std::ifstream fin(argv[1]), fout(argv[2]), fans(argv[3]);\n",
        "    long long target, a1, a2, e1, e2;\n",
        "    if (!(fin >> target)) return 2;\n",
        "    if (!(fans >> e1 >> e2) || e1 + e2 != target) return 2;\n",
        "    if (!(fout >> a1 >> a2)) {\n",
        "        std::cerr << \"missing pair in actual output\\n\";\n",
        "        return 1;\n",
        "    }\n",
        "    if (a1 + a2 != target) {\n",
        "        std::cerr << \"expected sum \" << target << \", got \" << (a1 + a2) << \"\\n\";\n",
        "        return 1;\n",
        "    }\n",
        "    return 0;\n",
        "}\n",
    );
    let checker_path = workspace.path.join("checker.cpp");
    fs::write(&checker_path, checker_src).expect("write checker.cpp");

    let options = TestOptions {
        checker: Some(checker_path),
        ..TestOptions::default()
    };
    let summary = Tester::run_suite_report(&binary, &options)
        .expect("custom checker suite execution should succeed");
    assert_eq!(
        summary,
        SuiteSummary {
            passed: 2,
            total: 3,
        }
    );
}

/// Verifies `--case` runs only the requested case ID and errors when the requested ID does not exist.
#[test]
fn case_filter_runs_selected_case_and_errors_when_missing() {
    let workspace = TempWorkspace::new("argo_case_filter");
    let source = concat!(
        "#include <iostream>\n",
        "int main() {\n",
        "    int x;\n",
        "    if (!(std::cin >> x)) return 1;\n",
        "    std::cout << (x * 2) << '\\n';\n",
        "    return 0;\n",
        "}\n",
    );
    let (_, binary, tests_dir) = compile_cpp_solution(&workspace.path, "double_it", source);

    fs::write(tests_dir.join("in_1.txt"), "3\n").expect("write in_1");
    fs::write(tests_dir.join("out_1.txt"), "999\n").expect("write out_1");
    fs::write(tests_dir.join("in_2.txt"), "5\n").expect("write in_2");
    fs::write(tests_dir.join("out_2.txt"), "10\n").expect("write out_2");

    let only_two = TestOptions {
        case_filter: Some("2".to_string()),
        ..TestOptions::default()
    };
    let summary = Tester::run_suite_report(&binary, &only_two)
        .expect("filtered suite for existing case 2 should succeed");
    assert_eq!(
        summary,
        SuiteSummary {
            passed: 1,
            total: 1,
        }
    );

    let missing_case = TestOptions {
        case_filter: Some("42".to_string()),
        ..TestOptions::default()
    };
    let err = Tester::run_suite_report(&binary, &missing_case)
        .expect_err("missing case filter must return an error");
    assert!(
        err.to_string().contains("42"),
        "expected missing case error to mention '42', got: {err}"
    );
}

/// Verifies `execute_test_with_options` with `rebuild: true` recompiles a stale binary so the
/// updated v2 output passes the suite.
#[test]
fn execute_test_with_rebuild_recompiles_stale_binary() {
    let workspace = TempWorkspace::new("argo_rebuild_stale");
    let _cwd = CwdGuard::enter(&workspace.path);
    let v1_source = concat!(
        "#include <iostream>\n",
        "int main() {\n",
        "    std::cout << \"v1\\n\";\n",
        "    return 0;\n",
        "}\n",
    );
    let (source_path, binary, tests_dir) =
        compile_cpp_solution(&workspace.path, "versioned", v1_source);

    fs::write(tests_dir.join("in_1.txt"), "").expect("write in_1");
    fs::write(tests_dir.join("out_1.txt"), "v2\n").expect("write out_1");

    let before_summary = Tester::run_suite_report(&binary, &TestOptions::default())
        .expect("initial v1 suite should run");
    assert_eq!(
        before_summary,
        SuiteSummary {
            passed: 0,
            total: 1,
        }
    );

    let v2_source = concat!(
        "#include <iostream>\n",
        "int main() {\n",
        "    std::cout << \"v2\\n\";\n",
        "    return 0;\n",
        "}\n",
    );
    fs::write(&source_path, v2_source).expect("write v2 source");

    let older = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let newer = UNIX_EPOCH + Duration::from_secs(1_700_000_120);
    fs::File::options()
        .write(true)
        .open(&binary)
        .expect("open binary")
        .set_modified(older)
        .expect("set older binary mtime");
    fs::File::options()
        .write(true)
        .open(&source_path)
        .expect("open source")
        .set_modified(newer)
        .expect("set newer source mtime");

    assert!(Compiler::is_binary_stale(&binary).is_some());

    let rebuild_options = TestOptions {
        rebuild: true,
        ..TestOptions::default()
    };
    Tester::execute_test_with_options(
        Some(source_path.to_str().expect("utf-8 source path")),
        false,
        true,
        rebuild_options,
        &Configuration::default(),
    )
    .expect("execute_test_with_options with rebuild should succeed");

    assert!(Compiler::is_binary_stale(&binary).is_none());

    let after_summary = Tester::run_suite_report(&binary, &TestOptions::default())
        .expect("post-rebuild suite should succeed");
    assert_eq!(
        after_summary,
        SuiteSummary {
            passed: 1,
            total: 1,
        }
    );
}

/// Verifies `CaseManager` add, numeric-sorted list (`1, 2, 10`), and remove lifecycle plus errors.
#[test]
fn case_manager_add_list_numeric_sort_and_remove() {
    let workspace = TempWorkspace::new("argo_case_mgr");
    let tests_dir = workspace.path.join(".argo").join("tests").join("sol");

    let id1 = CaseManager::add_case_in_dir(&tests_dir, "1 2\n", "3\n").expect("add case 1");
    let id2 = CaseManager::add_case_in_dir(&tests_dir, "4 5\n", "9\n").expect("add case 2");
    assert_eq!(id1, 1);
    assert_eq!(id2, 2);

    fs::write(tests_dir.join("in_10.txt"), "10 20\n").expect("write in_10");
    fs::write(tests_dir.join("out_10.txt"), "30\n").expect("write out_10");

    let id11 = CaseManager::add_case_in_dir(&tests_dir, "11\n", "11\n").expect("add case 11");
    assert_eq!(id11, 11);

    let listed = CaseManager::list_cases_in_dir(&tests_dir).expect("list cases");
    let ids: Vec<&str> = listed.iter().map(|entry| entry.id.as_str()).collect();
    assert_eq!(ids, vec!["1", "2", "10", "11"]);
    assert_eq!(listed[0].input_bytes, 4);
    assert_eq!(listed[0].output_bytes, Some(2));
    assert!(listed[0].output_path.is_some());

    CaseManager::remove_case_in_dir(&tests_dir, "2").expect("remove case 2");
    assert!(!tests_dir.join("in_2.txt").exists());
    assert!(!tests_dir.join("out_2.txt").exists());

    let remaining: Vec<String> = CaseManager::list_cases_in_dir(&tests_dir)
        .expect("list remaining")
        .into_iter()
        .map(|entry| entry.id)
        .collect();
    assert_eq!(remaining, vec!["1", "10", "11"]);

    let missing_err = CaseManager::remove_case_in_dir(&tests_dir, "2")
        .expect_err("removing missing case ID must error");
    assert!(missing_err.to_string().contains("2"));

    let invalid_err = CaseManager::remove_case_in_dir(&tests_dir, "../1")
        .expect_err("removing path-traversal case ID must error");
    assert!(invalid_err.to_string().contains("Invalid"));
}

/// Verifies `Runner::execute_captured_with_args` forwards CLI arguments and CLI parsing accepts
/// the new `test` flags and `case` subcommands.
#[test]
fn runner_with_args_and_cli_parsing_work() {
    let workspace = TempWorkspace::new("argo_args_cli");
    let script = workspace.path.join("echo_args.sh");
    fs::write(
        &script,
        "#!/bin/sh\nprintf '%s|%s|%s' \"$1\" \"$2\" \"$3\"\n",
    )
    .expect("write script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod script");
    }
    let input_file = workspace.path.join("in.txt");
    fs::write(&input_file, "").expect("write input");

    let args = vec!["alpha".to_string(), "beta".to_string(), "gamma".to_string()];
    let flags = RunnerFlags {
        quiet_meta: true,
        ..RunnerFlags::default()
    };
    let result = Runner::execute_captured_with_args(&script, &args, &input_file, flags)
        .expect("execute_captured_with_args should succeed");
    assert!(result.status.success());
    assert_eq!(result.stdout, "alpha|beta|gamma");

    let parsed_test = Cli::try_parse_from([
        "argo",
        "test",
        "A",
        "--eps",
        "1e-6",
        "--ignore-case",
        "--checker",
        "chk.cpp",
        "--case",
        "2",
        "--rebuild",
    ])
    .expect("argo test flags should parse");
    match parsed_test.command {
        Commands::Test(test_args) => {
            assert_eq!(test_args.target.as_deref(), Some("A"));
            assert_eq!(test_args.eps, Some(1e-6));
            assert!(test_args.ignore_case);
            assert_eq!(test_args.checker, Some(PathBuf::from("chk.cpp")));
            assert_eq!(test_args.case.as_deref(), Some("2"));
            assert!(test_args.rebuild);
        }
        _ => panic!("expected Commands::Test"),
    }

    let parsed_case =
        Cli::try_parse_from(["argo", "case", "rm", "3", "A"]).expect("argo case rm should parse");
    match parsed_case.command {
        Commands::Case(case_args) => match case_args.command {
            CaseSubcommand::Rm { id, target } => {
                assert_eq!(id, "3");
                assert_eq!(target.as_deref(), Some("A"));
            }
            _ => panic!("expected CaseSubcommand::Rm"),
        },
        _ => panic!("expected Commands::Case"),
    }
}
