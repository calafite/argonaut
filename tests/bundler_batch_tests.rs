use argonaut::bundler::{BundleOptions, BundleStrategyKind, Bundler, local_strip::LocalStripper};
use argonaut::config::settings::Configuration;
use argonaut::parser::server::{ListenOptions, ProblemListener};
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

/// Counter used to guarantee unique temporary workspace paths across concurrent tests.
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// Process-wide mutex serializing tests that mutate the current working directory.
static CWD_MUTEX: Mutex<()> = Mutex::new(());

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

/// RAII guard that acquires `CWD_MUTEX`, switches to a target directory, and restores the
/// original working directory on drop before releasing the lock.
struct CwdGuard {
    /// Original working directory captured before switching.
    original_dir: PathBuf,
    /// Mutex guard kept alive until after the original working directory is restored.
    _lock: MutexGuard<'static, ()>,
}

impl CwdGuard {
    /// Acquires the working-directory lock and sets the process current directory to `target`.
    fn enter(target: &Path) -> Self {
        let lock = match CWD_MUTEX.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let original_dir = std::env::current_dir().expect("failed to query current directory");
        std::env::set_current_dir(target).expect("failed to switch current directory");
        Self {
            original_dir,
            _lock: lock,
        }
    }
}

impl Drop for CwdGuard {
    /// Restores the original working directory before dropping the mutex guard.
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.original_dir);
    }
}

/// Allocates an available ephemeral TCP port on `127.0.0.1`.
fn reserve_loopback_port() -> u16 {
    let listener =
        TcpListener::bind("127.0.0.1:0").expect("failed to bind ephemeral loopback port");
    listener
        .local_addr()
        .expect("failed to read local socket address")
        .port()
}

/// Connects to `127.0.0.1:<port>`, retrying briefly while the background listener starts up.
fn connect_with_retry(port: u16) -> TcpStream {
    let addr = format!("127.0.0.1:{port}");
    for _ in 0..100 {
        match TcpStream::connect(&addr) {
            Ok(stream) => {
                stream
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .expect("failed to set read timeout");
                stream
                    .set_write_timeout(Some(Duration::from_secs(10)))
                    .expect("failed to set write timeout");
                return stream;
            }
            Err(_) => thread::sleep(Duration::from_millis(20)),
        }
    }
    panic!("timed out waiting for ProblemListener on {addr}");
}

/// Sends a JSON `POST` payload to `127.0.0.1:<port>` and returns `(status_code, response_body)`.
fn post_json(port: u16, json_body: &str) -> (u16, String) {
    let mut stream = connect_with_retry(port);
    let request = format!(
        "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        json_body.len(),
        json_body
    );
    stream
        .write_all(request.as_bytes())
        .expect("failed to write HTTP request");

    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("failed to read HTTP response");
    let status_line = response.lines().next().unwrap_or_default();
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or_else(|| panic!("invalid HTTP status line: {status_line:?}\n{response}"));
    (code, response)
}

/// Verifies `LocalStripper::strip_local` drops `#ifdef LOCAL`, `#if defined(LOCAL)`, and
/// `#if defined LOCAL` blocks while preserving `#else` bodies and stripping directive lines.
#[test]
fn strip_local_handles_ifdef_defined_and_else_branches() {
    let source = concat!(
        "#include <iostream>\n",
        "#ifdef LOCAL\n",
        "#include \"debug.h\"\n",
        "#define dbg(x) cerr << (x) << '\\n'\n",
        "#else\n",
        "#define dbg(x)\n",
        "#endif\n",
        "#if defined(LOCAL)\n",
        "int local_only_a = 1;\n",
        "#endif\n",
        "#if defined LOCAL\n",
        "int local_only_b = 2;\n",
        "#else\n",
        "int prod_only = 3;\n",
        "#endif\n",
    );

    let stripped = LocalStripper::strip_local(source);
    assert!(stripped.contains("#include <iostream>"));
    assert!(stripped.contains("#define dbg(x)\n"));
    assert!(stripped.contains("int prod_only = 3;"));
    assert!(!stripped.contains("debug.h"));
    assert!(!stripped.contains("local_only_a"));
    assert!(!stripped.contains("local_only_b"));
    assert!(!stripped.contains("#ifdef LOCAL"));
    assert!(!stripped.contains("#if defined"));
    assert!(!stripped.contains("#else"));
    assert!(!stripped.contains("#endif"));
}

/// Verifies `LocalStripper::strip_local` handles `#ifndef LOCAL`, `#if !defined(LOCAL)`, and
/// `#if !defined LOCAL` by emitting the `then` branch and dropping any `#else` branch.
#[test]
fn strip_local_handles_ifndef_and_negated_defined_forms() {
    let source = concat!(
        "#ifndef LOCAL\n",
        "const bool fast_io = true;\n",
        "#else\n",
        "const bool fast_io = false;\n",
        "#endif\n",
        "#if !defined(LOCAL)\n",
        "int release_a = 10;\n",
        "#endif\n",
        "#if !defined LOCAL\n",
        "int release_b = 20;\n",
        "#else\n",
        "int debug_b = 99;\n",
        "#endif\n",
    );

    let stripped = LocalStripper::strip_local(source);
    assert!(stripped.contains("const bool fast_io = true;"));
    assert!(stripped.contains("int release_a = 10;"));
    assert!(stripped.contains("int release_b = 20;"));
    assert!(!stripped.contains("fast_io = false"));
    assert!(!stripped.contains("debug_b"));
    assert!(!stripped.contains("#ifndef"));
    assert!(!stripped.contains("!defined"));
    assert!(!stripped.contains("#else"));
    assert!(!stripped.contains("#endif"));
}

/// Verifies nested `#if`/`#ifdef` blocks inside a dropped `LOCAL` region do not prematurely close
/// the outer guard, while nested blocks inside kept regions are preserved verbatim.
#[test]
fn strip_local_tracks_nested_conditionals_cleanly() {
    let source = concat!(
        "#ifdef LOCAL\n",
        "#ifdef VERBOSE\n",
        "int verbose_log = 1;\n",
        "#else\n",
        "int quiet_log = 2;\n",
        "#endif\n",
        "int still_local = 3;\n",
        "#endif\n",
        "#ifndef LOCAL\n",
        "#ifdef __linux__\n",
        "int linux_prod = 4;\n",
        "#endif\n",
        "#endif\n",
        "int always_kept = 5;\n",
    );

    let stripped = LocalStripper::strip_local(source);
    assert!(!stripped.contains("verbose_log"));
    assert!(!stripped.contains("quiet_log"));
    assert!(!stripped.contains("still_local"));
    assert!(stripped.contains("#ifdef __linux__\nint linux_prod = 4;\n#endif\n"));
    assert!(stripped.contains("int always_kept = 5;"));
}

/// Verifies `LocalStripper::strip_local` ignores `#ifdef LOCAL` and `#endif` tokens inside
/// multi-line block comments and C++11 raw string literals.
#[test]
fn strip_local_ignores_directives_in_block_comments_and_raw_strings() {
    let source = concat!(
        "/*\n",
        "#ifdef LOCAL\n",
        "commented_out\n",
        "#endif\n",
        "*/\n",
        "const char* raw_doc = R\"delim(\n",
        "#ifdef LOCAL\n",
        "inside_raw_string\n",
        "#endif\n",
        ")delim\";\n",
        "#ifdef LOCAL\n",
        "const char* tricky = R\"end(\n",
        "#endif\n",
        ")end\";\n",
        "int drop_after_raw = 1;\n",
        "#endif\n",
        "int survived = 42;\n",
    );

    let stripped = LocalStripper::strip_local(source);
    assert!(stripped.contains("commented_out"));
    assert!(stripped.contains("inside_raw_string"));
    assert!(!stripped.contains("tricky"));
    assert!(!stripped.contains("drop_after_raw"));
    assert!(stripped.contains("int survived = 42;"));
}

/// Verifies `LocalStripper::strip_local` output compiles cleanly with `g++ -std=c++20` without
/// `-DLOCAL` and executes the non-local branch at runtime.
#[test]
fn strip_local_output_compiles_with_gpp_without_local_define() {
    let workspace = TempWorkspace::new("argo_strip_local_cpp");
    let source = concat!(
        "#include <iostream>\n",
        "#include <string>\n",
        "#ifdef LOCAL\n",
        "#include \"missing_local_only_header.hpp\"\n",
        "static int secret_debug() { return 999; }\n",
        "#else\n",
        "static int secret_debug() { return 7; }\n",
        "#endif\n",
        "#ifndef LOCAL\n",
        "constexpr int prod_bias = 35;\n",
        "#else\n",
        "#error should_have_been_stripped\n",
        "#endif\n",
        "int main() {\n",
        "    std::string raw = R\"doc(\n",
        "#ifdef LOCAL\n",
        ")doc\";\n",
        "    std::cout << (secret_debug() + prod_bias) << ':' << (raw.find(\"LOCAL\") != std::string::npos) << '\\n';\n",
        "    return 0;\n",
        "}\n",
    );

    let stripped = LocalStripper::strip_local(source);
    let cpp_path = workspace.path.join("stripped.cpp");
    let bin_path = workspace.path.join("stripped.out");
    fs::write(&cpp_path, &stripped).expect("failed to write stripped C++ file");

    let compile = Command::new("g++")
        .arg("-std=c++20")
        .arg(&cpp_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("failed to invoke g++");
    assert!(
        compile.status.success(),
        "g++ failed to compile stripped output:\n{}\n{}",
        String::from_utf8_lossy(&compile.stderr),
        stripped
    );

    let run = Command::new(&bin_path)
        .output()
        .expect("failed to execute compiled binary");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "42:1");
}

/// Verifies `Bundler::execute_bundle` applies `--strip-local` before writing the bundled file.
#[test]
fn bundler_execute_bundle_strips_local_when_enabled() {
    let workspace = TempWorkspace::new("argo_bundle_strip_exec");
    let helper_hpp = workspace.path.join("dbg.hpp");
    let main_cpp = workspace.path.join("main.cpp");
    let out_cpp = workspace.path.join("submit.cpp");

    fs::write(&helper_hpp, "int helper_fn() { return 5; }\n").unwrap();
    fs::write(
        &main_cpp,
        concat!(
            "#include \"dbg.hpp\"\n",
            "#ifdef LOCAL\n",
            "int local_var = 11;\n",
            "#endif\n",
            "int main() { return helper_fn(); }\n",
        ),
    )
    .unwrap();

    let options = BundleOptions {
        out: Some(out_cpp.clone()),
        include_dirs: vec![workspace.path.to_string_lossy().into_owned()],
        minify: false,
        strategy: BundleStrategyKind::Topological,
        verify: true,
        strip_local: true,
        copy: false,
    };
    let config = Configuration::default();
    Bundler::execute_bundle(&main_cpp, options, &config)
        .expect("Bundler::execute_bundle should succeed");

    let bundled = fs::read_to_string(&out_cpp).unwrap();
    assert!(bundled.contains("helper_fn"));
    assert!(!bundled.contains("local_var"));
    assert!(!bundled.contains("#ifdef LOCAL"));
}

/// Verifies `ProblemListener::generate_short_name` for CodeChef, SPOJ, Luogu, QOJ, and DMOJ URLs.
#[test]
fn generate_short_name_supports_expanded_judges() {
    assert_eq!(
        ProblemListener::generate_short_name("https://www.codechef.com/problems/flow001"),
        Some("FLOW001".to_string())
    );
    assert_eq!(
        ProblemListener::generate_short_name("https://www.spoj.com/problems/prime1/"),
        Some("PRIME1".to_string())
    );
    assert_eq!(
        ProblemListener::generate_short_name("https://www.luogu.com.cn/problem/p1001"),
        Some("P1001".to_string())
    );
    assert_eq!(
        ProblemListener::generate_short_name("https://qoj.ac/problem/1234"),
        Some("1234".to_string())
    );
    assert_eq!(
        ProblemListener::generate_short_name("https://dmoj.ca/problem/CCC20S1?locale=en"),
        Some("ccc20s1".to_string())
    );
}

/// Verifies `ProblemListener::start_with_options` groups a 2-problem batch inside `<group>/<name>/`,
/// writes `.argo/tests/<name>/` fixtures, and exits cleanly after problem 2 when
/// `exit_after_batch` is enabled.
#[test]
fn problem_listener_groups_batch_and_exits_after_completion() {
    let workspace = TempWorkspace::new("argo_batch_server");
    let _cwd_guard = CwdGuard::enter(&workspace.path);
    let port = reserve_loopback_port();
    let config = Configuration::default();
    let options = ListenOptions {
        port,
        short_override: true,
        group_batch: true,
        exit_after_batch: true,
    };

    let server_handle =
        thread::spawn(move || ProblemListener::start_with_options(options, &config));

    let payload_a = r#"{
        "name": "A. First Task",
        "group": "Codeforces - Round 950",
        "url": "https://codeforces.com/contest/1980/problem/A",
        "timeLimit": 1000,
        "memoryLimit": 256,
        "tests": [{"input": "1\n", "output": "YES\n"}],
        "batch": {"id": "batch-950", "size": 2}
    }"#;
    let payload_b = r#"{
        "name": "B. Second Task",
        "group": "Codeforces - Round 950",
        "url": "https://codeforces.com/contest/1980/problem/B",
        "timeLimit": 2000,
        "memoryLimit": 512,
        "tests": [{"input": "2\n", "output": "NO\n"}],
        "batch": {"id": "batch-950", "size": 2}
    }"#;

    let (status_a, _) = post_json(port, payload_a);
    assert_eq!(status_a, 200);

    let (status_b, _) = post_json(port, payload_b);
    assert_eq!(status_b, 200);

    let server_result = server_handle
        .join()
        .expect("listener thread should not panic");
    assert!(
        server_result.is_ok(),
        "listener should exit cleanly after batch completion: {server_result:?}"
    );

    let group_dir = workspace.path.join("codeforces_round_950");
    let prob_a_cpp = group_dir.join("1980A/1980A.cpp");
    let prob_a_in = group_dir.join("1980A/.argo/tests/1980A/in_1.txt");
    let prob_a_out = group_dir.join("1980A/.argo/tests/1980A/out_1.txt");

    let prob_b_cpp = group_dir.join("1980B/1980B.cpp");
    let prob_b_in = group_dir.join("1980B/.argo/tests/1980B/in_1.txt");
    let prob_b_out = group_dir.join("1980B/.argo/tests/1980B/out_1.txt");

    assert!(prob_a_cpp.is_file());
    assert!(prob_b_cpp.is_file());
    assert_eq!(fs::read_to_string(&prob_a_in).unwrap(), "1\n");
    assert_eq!(fs::read_to_string(&prob_a_out).unwrap(), "YES\n");
    assert_eq!(fs::read_to_string(&prob_b_in).unwrap(), "2\n");
    assert_eq!(fs::read_to_string(&prob_b_out).unwrap(), "NO\n");
}
