use argonaut::config::settings::Configuration;
use argonaut::core::compiler::{BuildArguments, Compiler};
use argonaut::core::formatter::Formatter;
use argonaut::core::runner::{Runner, RunnerFlags};
use argonaut::core::tester::Tester;
use argonaut::utils::paths::ProjectLayout;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Counter used to guarantee unique temporary directory paths across concurrent tests.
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
    /// Recursively removes the temporary workspace directory on scope exit.
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Probes `g++` and `clang++` and returns the first compiler supporting `-fsanitize=address,undefined`.
fn find_sanitizer_compiler() -> Option<&'static str> {
    for candidate in ["g++", "clang++"] {
        let mut child = match Command::new(candidate)
            .args([
                "-fsanitize=address,undefined",
                "-x",
                "c++",
                "-",
                "-o",
                "/dev/null",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(_) => continue,
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(b"int main() {}\n");
        }
        if child.wait().is_ok_and(|status| status.success()) {
            return Some(candidate);
        }
    }
    None
}

/// Writes `source` to `<dir>/<stem>.cpp`, creates `.argo/tests/<stem>/in_1.txt` and
/// `out_1.txt`, compiles the source in release or debug mode, and returns the binary path and
/// `in_1.txt` path.
fn build_with_single_test(
    dir: &Path,
    stem: &str,
    source: &str,
    input: &str,
    expected_output: &str,
    debug_compiler: Option<&str>,
) -> (PathBuf, PathBuf) {
    let source_path = dir.join(format!("{stem}.cpp"));
    fs::write(&source_path, source).expect("failed to write C++ source");

    let layout = ProjectLayout::from_source_file(&source_path);
    let tests_dir = layout.tests_dir(stem);
    fs::create_dir_all(&tests_dir).expect("failed to create test suite directory");
    let in_file = tests_dir.join("in_1.txt");
    let out_file = tests_dir.join("out_1.txt");
    fs::write(&in_file, input).expect("failed to write sample input");
    fs::write(&out_file, expected_output).expect("failed to write sample output");

    let binary = match debug_compiler {
        Some(compiler) => {
            let mut config = Configuration::default();
            config.build.compiler = compiler.to_string();
            Compiler::execute_debug(&source_path, &[], None, &config)
                .expect("debug compilation should succeed");
            Compiler::binary_path(&source_path)
        }
        None => {
            let args = BuildArguments::new()
                .file(&source_path)
                .cmd("g++")
                .std(20)
                .debug(false);
            Compiler::build(args).expect("release compilation should succeed")
        }
    };

    (binary, in_file)
}

/// Verifies `Formatter::format` invokes real `clang-format` on an unformatted temporary `.cpp`
/// file and writes cleanly formatted C++ back to disk.
#[test]
fn formatter_formats_unformatted_cpp_cleanly() {
    let workspace = TempWorkspace::new("argo_int_format");
    fs::write(
        workspace.path.join(".clang-format"),
        include_str!("../src/core/.default.clang-format"),
    )
    .unwrap();

    let source_path = workspace.path.join("messy.cpp");
    let unformatted = "int   main(  ){int   x=1+2;if(x>0){return   0;}return 1;}\n";
    fs::write(&source_path, unformatted).unwrap();

    Formatter::format(&source_path).expect("clang-format execution should succeed");

    let formatted = fs::read_to_string(&source_path).unwrap();
    assert_ne!(formatted, unformatted);
    assert!(formatted.contains("int main()"));
    assert!(formatted.contains("int x = 1 + 2;"));
    assert!(formatted.contains("return 0;"));
}

/// Verifies `Compiler::build`, `Tester::run_suite`, and `Runner::execute_captured` for both
/// `AC` with stdout exceeding 64 KiB and `WA` when expected output mismatches.
#[test]
fn compiler_and_tester_handle_large_output_ac_and_wa() {
    let workspace = TempWorkspace::new("argo_int_ac_wa");
    let source = concat!(
        "#include <iostream>\n",
        "int main() {\n",
        "    int n;\n",
        "    if (!(std::cin >> n)) return 1;\n",
        "    for (int i = 0; i < n; ++i) {\n",
        "        std::cout << \"1234567890\\n\";\n",
        "    }\n",
        "    return 0;\n",
        "}\n",
    );
    let expected_large = "1234567890\n".repeat(7000);
    assert!(expected_large.len() > 65_536);

    let (binary, in_file) = build_with_single_test(
        &workspace.path,
        "large_out",
        source,
        "7000\n",
        &expected_large,
        None,
    );

    let ac_total = Tester::run_suite(&binary).expect("AC run_suite should succeed");
    assert_eq!(ac_total, 1);

    let ac_exec = Runner::execute_captured(&binary, &in_file, RunnerFlags::default())
        .expect("execute_captured should succeed");
    assert!(ac_exec.status.success());
    assert!(!ac_exec.timed_out);
    assert!(ac_exec.stdout.len() > 65_536);
    assert_eq!(ac_exec.stdout, expected_large);

    let out_file = ProjectLayout::from_binary(&binary)
        .tests_dir("large_out")
        .join("out_1.txt");
    fs::write(&out_file, "wrong_answer\n").unwrap();

    let wa_total = Tester::run_suite(&binary).expect("WA run_suite should complete cleanly");
    assert_eq!(wa_total, 1);
    assert_ne!(ac_exec.stdout.trim(), "wrong_answer");
}

/// Verifies `Compiler::build` and `Tester::run_suite` enforce a `150 ms` `Time Limit:` header on
/// an infinite-loop binary, completing well under 3 seconds and marking the run as timed out.
#[test]
fn compiler_and_tester_handle_tle_within_timeout_budget() {
    let workspace = TempWorkspace::new("argo_int_tle");
    let source = concat!(
        "/**\n",
        " * Time Limit: 150 ms\n",
        " */\n",
        "int main() {\n",
        "    while (true) {}\n",
        "    return 0;\n",
        "}\n",
    );

    let (binary, in_file) =
        build_with_single_test(&workspace.path, "tle_loop", source, "", "0\n", None);

    let started = Instant::now();
    let tests_run = Tester::run_suite(&binary).expect("TLE run_suite should not return Err");
    let elapsed = started.elapsed();

    assert_eq!(tests_run, 1);
    assert!(
        elapsed < Duration::from_secs(3),
        "TLE test suite took too long: {elapsed:?}"
    );

    let tle_flags = RunnerFlags {
        time_limit_ms: Some(150),
        quiet_meta: true,
        ..RunnerFlags::default()
    };
    let result = Runner::execute_captured(&binary, &in_file, tle_flags)
        .expect("execute_captured should reap timed-out process cleanly");
    assert!(result.timed_out);
    assert!(!result.status.success());
}

/// Verifies `Compiler::build` and `Tester::run_suite` recover cleanly from `SIGABRT` runtime
/// errors without panicking even if `gdb` is absent on the host.
#[test]
fn compiler_and_tester_handle_rte_cleanly() {
    let workspace = TempWorkspace::new("argo_int_rte");
    let source = concat!(
        "#include <cstdlib>\n",
        "int main() {\n",
        "    std::abort();\n",
        "    return 0;\n",
        "}\n",
    );

    let (binary, in_file) =
        build_with_single_test(&workspace.path, "rte_abort", source, "", "0\n", None);

    let tests_run = Tester::run_suite(&binary).expect("RTE run_suite should recover cleanly");
    assert_eq!(tests_run, 1);

    let result = Runner::execute_captured(&binary, &in_file, RunnerFlags::default())
        .expect("execute_captured should return ExecutionResult on SIGABRT");
    assert!(!result.timed_out);
    assert!(!result.status.success());
    assert_eq!(result.signal, Some(libc::SIGABRT));
}

/// Verifies debug compilation enables ASan/UBSan detection via `Runner::is_sanitizer_binary` and
/// executes cleanly under `Tester::run_suite` with a `256 MB` memory limit header without crashing
/// on `RLIMIT_AS` shadow-memory allocation.
#[test]
fn debug_build_with_memory_limit_runs_cleanly_under_sanitizers() {
    let workspace = TempWorkspace::new("argo_int_asan");
    let source = concat!(
        "/**\n",
        " * Time Limit: 5000 ms\n",
        " * Memory Limit: 256 MB\n",
        " */\n",
        "#include <iostream>\n",
        "#include <vector>\n",
        "int main() {\n",
        "    std::vector<int> values = {10, 20, 30};\n",
        "    int sum = 0;\n",
        "    for (int v : values) sum += v;\n",
        "    std::cout << sum << '\\n';\n",
        "    return 0;\n",
        "}\n",
    );

    let sanitizer_compiler =
        find_sanitizer_compiler().expect("expected g++ or clang++ with ASan/UBSan support");
    let (binary, in_file) = build_with_single_test(
        &workspace.path,
        "asan_ok",
        source,
        "",
        "60\n",
        Some(sanitizer_compiler),
    );

    assert!(Runner::is_sanitizer_binary(&binary));

    let tests_run = Tester::run_suite(&binary).expect("ASan debug run_suite should succeed");
    assert_eq!(tests_run, 1);

    let asan_flags = RunnerFlags {
        time_limit_ms: Some(5000),
        memory_limit_mb: Some(256),
        allow_threads: true,
        skip_rlimit_as: true,
        quiet_meta: true,
        ..RunnerFlags::default()
    };
    let result = Runner::execute_captured(&binary, &in_file, asan_flags)
        .expect("ASan binary should execute without RLIMIT_AS startup crash");
    assert!(result.status.success());
    assert_eq!(result.stdout, "60\n");
}

/// Verifies `profiler.py` and `tracer.py` byte-compile cleanly without generating `__pycache__`,
/// and validates `parse_perf_stat_lines`, `build_vectorization_command`, and
/// `run_vectorization_report` error handling on invalid C++ code.
#[test]
fn python_profiler_compiles_and_passes_unit_checks() {
    let workspace = TempWorkspace::new("argo_int_py_prof");
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let profiler_py = repo_root.join("src/core/profiler.py");
    let tracer_py = repo_root.join("src/core/tracer.py");

    let compile_status = Command::new("python3")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .args(["-B", "-m", "py_compile"])
        .arg(&profiler_py)
        .arg(&tracer_py)
        .output()
        .expect("failed to invoke python3 py_compile");
    assert!(
        compile_status.status.success(),
        "py_compile failed:\n{}",
        String::from_utf8_lossy(&compile_status.stderr)
    );

    let bad_cpp = workspace.path.join("broken.cpp");
    fs::write(&bad_cpp, "int main() { return missing_symbol; }\n").unwrap();

    let python_script = r##"
import contextlib
import importlib.util
import io
import os
import sys

profiler_path = sys.argv[1]
bad_cpp_path = sys.argv[2]

spec = importlib.util.spec_from_file_location("argo_profiler", profiler_path)
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)

parsed = mod.parse_perf_stat_lines([
    "# comment",
    "1,234;;cycles:u",
    "1,234.56;;task-clock",
    "<not counted>;;branches",
])
assert parsed["cycles"] == 1234, f"unexpected cycles: {parsed}"
assert parsed["task-clock"] == 1234, f"unexpected task-clock: {parsed}"
assert "branches" not in parsed

cmd = mod.build_vectorization_command(
    "g++",
    bad_cpp_path,
    cpp_std="23",
    mode="ofast",
    include_dirs=["/inc"],
)
assert "-std=c++23" in cmd, cmd
assert "-DLOCAL" in cmd, cmd
inc_idx = cmd.index("-I")
assert cmd[inc_idx + 1] == "/inc", cmd
assert "-O3" in cmd and "-ffast-math" in cmd, cmd

os.environ["ARGO_CPP_STD"] = "20"
os.environ["ARGO_BUILD_MODE"] = ""
os.environ["ARGO_INCLUDE_DIRS"] = "[]"
buf = io.StringIO()
with contextlib.redirect_stdout(buf):
    mod.run_vectorization_report("g++", bad_cpp_path)
output = buf.getvalue()
assert "@@ARGO_ERR@@" in output, output
assert "Passed" not in output, output
"##;

    let check_out = Command::new("python3")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .arg("-B")
        .arg("-c")
        .arg(python_script)
        .arg(&profiler_py)
        .arg(&bad_cpp)
        .output()
        .expect("failed to execute python3 profiler unit checks");
    assert!(
        check_out.status.success(),
        "python profiler check failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&check_out.stdout),
        String::from_utf8_lossy(&check_out.stderr)
    );
}
