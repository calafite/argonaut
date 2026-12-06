use argonaut::config::settings::Configuration;
use argonaut::core::compiler::{BuildArguments, BuildMetadata, Compiler};
use argonaut::core::scaffold::Scaffold;
use argonaut::core::tester::Tester;
use argonaut::parser::payload::{ProblemPayload, TestCase};
use argonaut::parser::server::ProblemListener;
use argonaut::utils::paths::ProjectLayout;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

/// Counter used to guarantee unique temporary directory paths across concurrent tests.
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

/// Reads the full HTTP response from `stream` and returns its HTTP status code and response text.
fn read_http_response(stream: &mut TcpStream) -> (u16, String) {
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

/// Sends a raw HTTP request string to `127.0.0.1:<port>` and returns `(status_code, response)`.
fn send_raw_request(port: u16, raw_request: &str) -> (u16, String) {
    let mut stream = connect_with_retry(port);
    stream
        .write_all(raw_request.as_bytes())
        .expect("failed to write HTTP request");
    read_http_response(&mut stream)
}

/// Sends a chunked `POST` request exceeding `10 MiB` without a `Content-Length` header and
/// returns `(status_code, response)`.
fn send_oversized_chunked_post(port: u16) -> (u16, String) {
    let mut stream = connect_with_retry(port);
    let headers = concat!(
        "POST / HTTP/1.1\r\n",
        "Host: 127.0.0.1\r\n",
        "Transfer-Encoding: chunked\r\n",
        "Connection: close\r\n",
        "\r\n",
    );
    stream
        .write_all(headers.as_bytes())
        .expect("failed to write chunked headers");

    let one_mib_chunk = vec![b'x'; 1024 * 1024];
    for _ in 0..10 {
        let _ = stream.write_all(b"100000\r\n");
        let _ = stream.write_all(&one_mib_chunk);
        let _ = stream.write_all(b"\r\n");
    }
    let _ = stream.write_all(b"1\r\nx\r\n0\r\n\r\n");
    let _ = stream.flush();

    read_http_response(&mut stream)
}

/// Verifies `Compiler::fuzzy_match_candidates` across exact matches, single high-score matches,
/// multi-candidate clear winners, ambiguous runner-up failures, and below-threshold misses.
#[test]
fn fuzzy_match_candidates_covers_exact_clear_ambiguous_and_miss() {
    let exact = Compiler::fuzzy_match_candidates(
        "alpha",
        vec![
            (PathBuf::from("/tmp/alpha.out"), "alpha".to_string()),
            (PathBuf::from("/tmp/beta.out"), "beta".to_string()),
        ],
    )
    .expect("exact match should succeed");
    assert_eq!(exact.0, PathBuf::from("/tmp/alpha.out"));

    let single = Compiler::fuzzy_match_candidates(
        "shortst_path",
        vec![(
            PathBuf::from("/tmp/shortest_path.out"),
            "shortest_path".to_string(),
        )],
    )
    .expect("single high-score match should succeed");
    assert_eq!(single.0, PathBuf::from("/tmp/shortest_path.out"));

    let clear = Compiler::fuzzy_match_candidates(
        "shortest_path",
        vec![
            (
                PathBuf::from("/tmp/shortest_paths.out"),
                "shortest_paths".to_string(),
            ),
            (
                PathBuf::from("/tmp/segment_tree.out"),
                "segment_tree".to_string(),
            ),
        ],
    )
    .expect("clear winner should succeed");
    assert_eq!(clear.0, PathBuf::from("/tmp/shortest_paths.out"));

    let ambiguous = Compiler::fuzzy_match_candidates(
        "problem_a",
        vec![
            (PathBuf::from("/tmp/problem_1.out"), "problem_1".to_string()),
            (PathBuf::from("/tmp/problem_2.out"), "problem_2".to_string()),
        ],
    )
    .expect_err("closely scored runner-up should fail with ambiguity error");
    assert!(ambiguous.to_string().contains("Ambiguous target"));

    let miss = Compiler::fuzzy_match_candidates(
        "zzzzzzzz",
        vec![(PathBuf::from("/tmp/alpha.out"), "alpha".to_string())],
    );
    assert!(miss.is_err());
}

/// Verifies `Compiler::rank_cross_compiler` ranks RISC-V C++ targets in expected order and
/// returns `None` for non-cross or non-C++ compiler names.
#[test]
fn rank_cross_compiler_orders_riscv_and_filters_others() {
    let r64_linux = Compiler::rank_cross_compiler("riscv64-linux-gnu-g++").unwrap();
    let r64_elf = Compiler::rank_cross_compiler("riscv64-unknown-elf-g++").unwrap();
    let r32_linux = Compiler::rank_cross_compiler("riscv32-linux-gnu-g++").unwrap();
    let r32_elf = Compiler::rank_cross_compiler("riscv32-unknown-elf-g++").unwrap();

    assert!(r64_linux > r64_elf);
    assert!(r64_elf > r32_linux);
    assert!(r32_linux > r32_elf);
    assert_eq!(Compiler::rank_cross_compiler("x86_64-linux-gnu-g++"), None);
    assert_eq!(Compiler::rank_cross_compiler("riscv64-linux-gnu-gcc"), None);
    assert_eq!(Compiler::rank_cross_compiler("g++"), None);
}

/// Verifies `BuildMetadata` JSON round-trip persistence and `Compiler::is_binary_stale`
/// timestamp comparison when the source file becomes newer than its compiled binary.
#[test]
fn build_metadata_round_trip_and_binary_staleness() {
    let workspace = TempWorkspace::new("argo_int_meta");
    let source = workspace.path.join("sol.cpp");
    fs::write(&source, "int main() { return 0; }\n").unwrap();

    let include_dir = workspace.path.join("include");
    let args = BuildArguments::new()
        .file(&source)
        .includes(std::slice::from_ref(&include_dir))
        .cmd("g++")
        .std(20)
        .debug(true)
        .mode("");

    Compiler::write_build_meta(&args, true).expect("writing build metadata should succeed");

    let layout = ProjectLayout::from_source_file(&source);
    let binary = layout.binary("sol");
    let meta: BuildMetadata =
        Compiler::read_build_meta(&binary).expect("reading build metadata should succeed");
    assert_eq!(meta.source_path, source.canonicalize().unwrap());
    assert_eq!(meta.compiler, "g++");
    assert_eq!(meta.std_version, 20);
    assert!(meta.debug);
    assert!(meta.sanitizers);
    assert_eq!(meta.include_dirs, vec![include_dir]);

    let meta_json_path = layout.build_meta("sol");
    let raw_json = fs::read_to_string(&meta_json_path).unwrap();
    let decoded: BuildMetadata = serde_json::from_str(&raw_json).unwrap();
    assert_eq!(decoded, meta);

    fs::write(&binary, b"stub binary").unwrap();
    let older = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let newer = UNIX_EPOCH + Duration::from_secs(1_700_000_200);

    fs::File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(older)
        .unwrap();
    fs::File::options()
        .write(true)
        .open(&binary)
        .unwrap()
        .set_modified(newer)
        .unwrap();
    assert_eq!(Compiler::is_binary_stale(&binary), None);

    fs::File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(newer + Duration::from_secs(30))
        .unwrap();
    assert_eq!(
        Compiler::is_binary_stale(&binary),
        Some(source.canonicalize().unwrap())
    );
}

/// Verifies `ProblemListener::sanitize_name` and `ProblemListener::generate_short_name` across
/// punctuation runs, empty/punctuation-only fallback, and supported competitive programming URLs.
#[test]
fn problem_listener_sanitizes_names_and_extracts_short_names() {
    assert_eq!(ProblemListener::sanitize_name("A --- B!! C", true), "a_b_c");
    assert_eq!(ProblemListener::sanitize_name("!!!---???", true), "problem");
    assert_eq!(
        ProblemListener::sanitize_name("Task_01 Alpha", false),
        "Task_01_Alpha"
    );

    assert_eq!(
        ProblemListener::generate_short_name("https://codeforces.com/contest/1999/problem/A"),
        Some("1999A".to_string())
    );
    assert_eq!(
        ProblemListener::generate_short_name("https://codeforces.com/problemset/problem/1999/B"),
        Some("1999B".to_string())
    );
    assert_eq!(
        ProblemListener::generate_short_name("https://atcoder.jp/contests/abc350/tasks/abc350_a"),
        Some("abc350_a".to_string())
    );
    assert_eq!(
        ProblemListener::generate_short_name("https://cses.fi/problemset/task/1068"),
        Some("1068".to_string())
    );
    assert_eq!(
        ProblemListener::generate_short_name("https://open.kattis.com/problems/hello"),
        Some("hello".to_string())
    );
    assert_eq!(
        ProblemListener::generate_short_name("https://example.org/unknown/123"),
        None
    );
}

/// Verifies `ProblemListener::start` end-to-end over TCP for unsupported methods (`405`),
/// oversized `Content-Length` (`413`), oversized chunked bodies (`413`), invalid JSON (`400`),
/// and valid Competitive Companion payloads (`200`) that scaffold source and sample test files.
#[test]
fn problem_listener_http_server_validates_requests_and_scaffolds_payloads() {
    let workspace = TempWorkspace::new("argo_int_server");
    let _cwd_guard = CwdGuard::enter(&workspace.path);
    let port = reserve_loopback_port();
    let config = Configuration::default();

    thread::spawn(move || {
        let _ = ProblemListener::start(port, false, &config);
    });

    let (get_status, _) = send_raw_request(
        port,
        "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(get_status, 405);

    let (len_status, _) = send_raw_request(
        port,
        "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 10485761\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(len_status, 413);

    let (chunked_status, _) = send_oversized_chunked_post(port);
    assert_eq!(chunked_status, 413);

    let invalid_body = "{invalid json";
    let invalid_req = format!(
        "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        invalid_body.len(),
        invalid_body
    );
    let (bad_status, _) = send_raw_request(port, &invalid_req);
    assert_eq!(bad_status, 400);

    let valid_payload = r#"{
        "name": "A. Two Sum!!",
        "group": "Codeforces - Round 1",
        "url": "https://codeforces.com/contest/100/problem/A",
        "timeLimit": 1500,
        "memoryLimit": 256,
        "tests": [{"input": "2 3\n", "output": "5\n"}]
    }"#;
    let valid_req = format!(
        "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        valid_payload.len(),
        valid_payload
    );
    let (ok_status, _) = send_raw_request(port, &valid_req);
    assert_eq!(ok_status, 200);

    let problem_dir = workspace.path.join("a_two_sum");
    let cpp_file = problem_dir.join("a_two_sum.cpp");
    let in_file = problem_dir.join(".argo/tests/a_two_sum/in_1.txt");
    let out_file = problem_dir.join(".argo/tests/a_two_sum/out_1.txt");

    assert!(cpp_file.is_file());
    assert_eq!(fs::read_to_string(&in_file).unwrap(), "2 3\n");
    assert_eq!(fs::read_to_string(&out_file).unwrap(), "5\n");
    let cpp_content = fs::read_to_string(&cpp_file).unwrap();
    assert!(cpp_content.contains("Time Limit: 1500 ms"));
    assert!(cpp_content.contains("Memory Limit: 256 MB"));
}

/// Verifies `Scaffold::validate_name`, `Scaffold::create` overwrite guards, and
/// `Scaffold::from_parsed` preserving existing `.cpp` solutions.
#[test]
fn scaffold_validates_names_respects_force_and_preserves_existing_parsed() {
    let workspace = TempWorkspace::new("argo_int_scaffold");
    let _cwd_guard = CwdGuard::enter(&workspace.path);
    let config = Configuration::default();

    for invalid in ["", ".", "..", "a/b", "a\\b", "-flag"] {
        assert!(
            Scaffold::validate_name(invalid).is_err(),
            "expected invalid name {invalid:?} to be rejected"
        );
    }
    assert!(Scaffold::validate_name("valid_name-1").is_ok());

    Scaffold::create("sample_prob", false, &config).expect("initial scaffold should succeed");
    let cpp_path = workspace.path.join("sample_prob/sample_prob.cpp");
    assert!(cpp_path.is_file());

    fs::write(&cpp_path, "// custom user solution\n").unwrap();
    assert!(Scaffold::create("sample_prob", false, &config).is_err());
    assert_eq!(
        fs::read_to_string(&cpp_path).unwrap(),
        "// custom user solution\n"
    );

    Scaffold::create("sample_prob", true, &config).expect("forced scaffold should overwrite");
    assert_ne!(
        fs::read_to_string(&cpp_path).unwrap(),
        "// custom user solution\n"
    );

    fs::write(&cpp_path, "// preserved parsed solution\n").unwrap();
    let payload = ProblemPayload {
        name: "Sample".to_string(),
        group: "Test".to_string(),
        url: "https://example.com".to_string(),
        time_limit: 1000,
        memory_limit: 256,
        tests: vec![TestCase {
            input: "1\n".to_string(),
            output: "1\n".to_string(),
        }],
        batch: None,
    };
    let created = Scaffold::from_parsed("sample_prob", &payload, &config)
        .expect("from_parsed should succeed on existing file");
    assert!(!created);
    assert_eq!(
        fs::read_to_string(&cpp_path).unwrap(),
        "// preserved parsed solution\n"
    );
}

/// Verifies `Tester::save_tests` prunes stale `in_*.txt` and `out_*.txt` files when saving a
/// smaller set of test cases.
#[test]
fn tester_save_tests_prunes_stale_test_cases() {
    let workspace = TempWorkspace::new("argo_int_save_tests");
    let _cwd_guard = CwdGuard::enter(&workspace.path);

    let initial_cases = vec![
        TestCase {
            input: "1\n".to_string(),
            output: "1\n".to_string(),
        },
        TestCase {
            input: "2\n".to_string(),
            output: "4\n".to_string(),
        },
        TestCase {
            input: "3\n".to_string(),
            output: "9\n".to_string(),
        },
    ];
    Tester::save_tests("squares", &initial_cases).expect("saving initial tests should succeed");

    let tests_dir = workspace.path.join("squares/.argo/tests/squares");
    assert!(tests_dir.join("in_3.txt").is_file());
    assert!(tests_dir.join("out_3.txt").is_file());

    let updated_cases = vec![
        TestCase {
            input: "10\n".to_string(),
            output: "100\n".to_string(),
        },
        TestCase {
            input: "20\n".to_string(),
            output: "400\n".to_string(),
        },
    ];
    Tester::save_tests("squares", &updated_cases).expect("saving updated tests should succeed");

    assert_eq!(
        fs::read_to_string(tests_dir.join("in_1.txt")).unwrap(),
        "10\n"
    );
    assert_eq!(
        fs::read_to_string(tests_dir.join("out_2.txt")).unwrap(),
        "400\n"
    );
    assert!(!tests_dir.join("in_3.txt").exists());
    assert!(!tests_dir.join("out_3.txt").exists());
}
