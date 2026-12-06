use argonaut::config::settings::Configuration;
use argonaut::core::interact::{InteractConfig, InteractVerdict, Interactor};
use argonaut::core::stress::{StressConfig, StressOutcome, StressTester};
use argonaut::utils::paths::ProjectLayout;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// Monotonic counter ensuring unique temporary workspace paths across concurrent tests.
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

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

    /// Writes `contents` to `<workspace>/<filename>` and returns the resulting path.
    fn write_source(&self, filename: &str, contents: &str) -> PathBuf {
        let file_path = self.path.join(filename);
        fs::write(&file_path, contents).expect("failed to write C++ source fixture");
        file_path
    }
}

impl Drop for TempWorkspace {
    /// Recursively removes the temporary workspace directory on scope exit.
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Returns the `.argo/tests/<stem>` directory path for a source file in a workspace.
fn tests_dir_for_source(source: &Path) -> PathBuf {
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    ProjectLayout::from_source_file(source).tests_dir(&stem)
}

/// Verifies `StressTester::run_stress` passes all 8 trials when solution matches brute output.
#[test]
fn stress_passes_when_solution_matches_brute() {
    let workspace = TempWorkspace::new("argo_stress_pass");
    let sol = workspace.write_source(
        "sol.cpp",
        concat!(
            "#include <iostream>\n",
            "int main() {\n",
            "    long long a, b;\n",
            "    if (!(std::cin >> a >> b)) return 1;\n",
            "    std::cout << (a + b) << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    );
    let brute = workspace.write_source(
        "brute.cpp",
        concat!(
            "#include <iostream>\n",
            "int main() {\n",
            "    long long a, b;\n",
            "    if (!(std::cin >> a >> b)) return 1;\n",
            "    std::cout << (a + b) << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    );
    let generator = workspace.write_source(
        "gen.cpp",
        concat!(
            "#include <cstdlib>\n",
            "#include <iostream>\n",
            "int main(int argc, char** argv) {\n",
            "    long long seed = argc > 1 ? std::atoll(argv[1]) : 1;\n",
            "    std::cout << seed << ' ' << (seed * 2) << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    );

    let config = StressConfig {
        solution: sol,
        brute,
        generator,
        checker: None,
        cases: 8,
        jobs: 2,
        time_limit_ms: Some(2000),
        memory_limit_mb: None,
        eps: None,
        ignore_case: false,
        save: true,
    };

    let outcome =
        StressTester::run_stress(config, &Configuration::default()).expect("stress should succeed");
    assert_eq!(outcome, StressOutcome::Passed { cases: 8 });
}

/// Verifies `StressTester::run_stress` catches a bug on seed 3 and saves `in_1.txt` / `out_1.txt`.
#[test]
fn stress_detects_bug_and_saves_counterexample() {
    let workspace = TempWorkspace::new("argo_stress_fail");
    let sol = workspace.write_source(
        "buggy_sol.cpp",
        concat!(
            "#include <iostream>\n",
            "int main() {\n",
            "    long long x;\n",
            "    if (!(std::cin >> x)) return 1;\n",
            "    if (x % 3 == 0) {\n",
            "        std::cout << (x + 1) << '\\n';\n",
            "    } else {\n",
            "        std::cout << x << '\\n';\n",
            "    }\n",
            "    return 0;\n",
            "}\n",
        ),
    );
    let brute = workspace.write_source(
        "brute.cpp",
        concat!(
            "#include <iostream>\n",
            "int main() {\n",
            "    long long x;\n",
            "    if (!(std::cin >> x)) return 1;\n",
            "    std::cout << x << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    );
    let generator = workspace.write_source(
        "gen.cpp",
        concat!(
            "#include <cstdlib>\n",
            "#include <iostream>\n",
            "int main(int argc, char** argv) {\n",
            "    long long seed = argc > 1 ? std::atoll(argv[1]) : 1;\n",
            "    std::cout << seed << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    );

    let tests_dir = tests_dir_for_source(&sol);
    let config = StressConfig {
        solution: sol,
        brute,
        generator,
        checker: None,
        cases: 10,
        jobs: 2,
        time_limit_ms: Some(2000),
        memory_limit_mb: None,
        eps: None,
        ignore_case: false,
        save: true,
    };

    let outcome =
        StressTester::run_stress(config, &Configuration::default()).expect("stress should run");

    match outcome {
        StressOutcome::Failed {
            seed,
            verdict,
            detail: _,
            input,
            expected,
            actual,
            saved_case_id,
        } => {
            assert_eq!(seed, 3);
            assert_eq!(verdict, "WA");
            assert_eq!(input.trim(), "3");
            assert_eq!(expected.trim(), "3");
            assert_eq!(actual.trim(), "4");
            assert_eq!(saved_case_id, Some(1));
        }
        StressOutcome::Passed { .. } => panic!("expected stress test to fail on seed 3"),
    }

    let saved_in = fs::read_to_string(tests_dir.join("in_1.txt")).expect("in_1.txt should exist");
    let saved_out =
        fs::read_to_string(tests_dir.join("out_1.txt")).expect("out_1.txt should exist");
    assert_eq!(saved_in.trim(), "3");
    assert_eq!(saved_out.trim(), "3");
}

/// Verifies `Interactor::run_interaction` classifies `Accepted`, `WrongAnswer`, and `TimeLimitExceeded`.
#[test]
fn interact_covers_ac_wa_and_tle() {
    let workspace = TempWorkspace::new("argo_interact");
    let app_config = Configuration::default();

    let interactor = workspace.write_source(
        "judge.cpp",
        concat!(
            "#include <iostream>\n",
            "int main() {\n",
            "    const int secret = 42;\n",
            "    int guess = 0;\n",
            "    for (int step = 0; step < 30; ++step) {\n",
            "        if (!(std::cin >> guess)) {\n",
            "            std::cerr << \"solution disconnected before guessing secret\\n\";\n",
            "            return 1;\n",
            "        }\n",
            "        if (guess == secret) {\n",
            "            std::cout << \"=\\n\" << std::flush;\n",
            "            return 0;\n",
            "        }\n",
            "        if (guess < secret) {\n",
            "            std::cout << \"<\\n\" << std::flush;\n",
            "        } else {\n",
            "            std::cout << \">\\n\" << std::flush;\n",
            "        }\n",
            "    }\n",
            "    std::cerr << \"query limit exceeded\\n\";\n",
            "    return 1;\n",
            "}\n",
        ),
    );

    let ac_sol = workspace.write_source(
        "ac_sol.cpp",
        concat!(
            "#include <iostream>\n",
            "#include <string>\n",
            "int main() {\n",
            "    int lo = 1, hi = 100;\n",
            "    while (lo <= hi) {\n",
            "        int mid = (lo + hi) / 2;\n",
            "        std::cout << mid << '\\n' << std::flush;\n",
            "        std::string resp;\n",
            "        if (!(std::cin >> resp)) return 1;\n",
            "        if (resp == \"=\") return 0;\n",
            "        if (resp == \"<\") lo = mid + 1;\n",
            "        else hi = mid - 1;\n",
            "    }\n",
            "    return 0;\n",
            "}\n",
        ),
    );

    let ac_outcome = Interactor::run_interaction(
        InteractConfig {
            solution: ac_sol,
            interactor: interactor.clone(),
            time_limit_ms: 2000,
            memory_limit_mb: None,
            quiet: true,
            interactor_args: Vec::new(),
        },
        &app_config,
    )
    .expect("AC interaction should run");
    assert_eq!(ac_outcome.verdict, InteractVerdict::Accepted);
    assert!(!ac_outcome.transcript.is_empty());

    let wa_sol = workspace.write_source(
        "wa_sol.cpp",
        concat!(
            "#include <iostream>\n",
            "#include <string>\n",
            "int main() {\n",
            "    std::cout << 1 << '\\n' << std::flush;\n",
            "    std::string resp;\n",
            "    std::cin >> resp;\n",
            "    return 0;\n",
            "}\n",
        ),
    );

    let wa_outcome = Interactor::run_interaction(
        InteractConfig {
            solution: wa_sol,
            interactor: interactor.clone(),
            time_limit_ms: 2000,
            memory_limit_mb: None,
            quiet: true,
            interactor_args: Vec::new(),
        },
        &app_config,
    )
    .expect("WA interaction should run");
    assert_eq!(wa_outcome.verdict, InteractVerdict::WrongAnswer);

    let tle_sol = workspace.write_source(
        "tle_sol.cpp",
        concat!(
            "int main() {\n",
            "    volatile int x = 0;\n",
            "    while (true) { x = x + 1; }\n",
            "    return 0;\n",
            "}\n",
        ),
    );

    let started = Instant::now();
    let tle_outcome = Interactor::run_interaction(
        InteractConfig {
            solution: tle_sol,
            interactor,
            time_limit_ms: 200,
            memory_limit_mb: None,
            quiet: true,
            interactor_args: Vec::new(),
        },
        &app_config,
    )
    .expect("TLE interaction should run");
    let elapsed = started.elapsed();
    assert_eq!(tle_outcome.verdict, InteractVerdict::TimeLimitExceeded);
    assert!(
        elapsed.as_secs_f64() < 2.0,
        "TLE interaction took too long: {elapsed:?}"
    );
}
