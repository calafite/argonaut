// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19
/// shared integration fixtures for compiler and parser behavior.
mod common;

use argonaut::config::settings::Configuration;
use argonaut::core::compiler::{BuildArguments, BuildMetadata, Compiler};
use argonaut::core::scaffold::Scaffold;
use argonaut::core::tester::Tester;
use argonaut::parser::payload::{ProblemPayload, TestCase};
use argonaut::parser::server::ProblemListener;
use argonaut::utils::paths::ProjectLayout;
use common::{CwdGuard, TempWorkspace};
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

/// allocates an available ephemeral TCP port on `127.0.0.1`.
fn loopback_port() -> u16 {
    let listener =
        TcpListener::bind("127.0.0.1:0").expect("failed to bind ephemeral loopback port");
    listener
        .local_addr()
        .expect("failed to read local socket address")
        .port()
}

/// connects to the local listener, retrying startup refusal briefly and preserving terminal errors.
fn retry_connect(port: u16) -> TcpStream {
    let address = format!("127.0.0.1:{port}");
    let mut last_error = None;
    for _ in 0..100 {
        match TcpStream::connect(&address) {
            Ok(stream) => {
                stream
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .expect("failed to set read timeout");
                stream
                    .set_write_timeout(Some(Duration::from_secs(10)))
                    .expect("failed to set write timeout");
                return stream;
            }
            Err(error) if startup_retry(error.kind()) => last_error = Some(error),
            Err(error) => panic!("failed to connect to {address}: {error}"),
        }
        thread::sleep(Duration::from_millis(20));
    }
    let last_error =
        last_error.expect("at least one connection attempt should fail before success");
    panic!("timed out waiting for the listener on {address}: {last_error}");
}

/// identifies connection errors that can occur before the listener starts.
fn startup_retry(error_kind: std::io::ErrorKind) -> bool {
    matches!(
        error_kind,
        std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::ConnectionReset
    )
}

/// reads the full HTTP response from the stream and returns its status code and response text.
fn http_response(stream: &mut TcpStream) -> (u16, String) {
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("failed to read HTTP response");
    let status_line = response.lines().next().unwrap_or_default();
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|status_token| status_token.parse::<u16>().ok())
        .unwrap_or_else(|| panic!("invalid HTTP status line: {status_line:?}\n{response}"));
    (status_code, response)
}

/// sends a raw HTTP request to the local listener and returns its status code and response text.
fn raw_request(port: u16, raw_request: &str) -> (u16, String) {
    let mut stream = retry_connect(port);
    stream
        .write_all(raw_request.as_bytes())
        .expect("failed to write HTTP request");
    http_response(&mut stream)
}

/// sends an oversized chunked POST request and reads the server response.
fn oversized_post(port: u16) -> (u16, String) {
    let mut stream = retry_connect(port);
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

    let megabyte_chunk = vec![b'x'; 1024 * 1024];
    for _ in 0..10 {
        stream
            .write_all(b"100000\r\n")
            .expect("failed to write chunk size");
        stream
            .write_all(&megabyte_chunk)
            .expect("failed to write chunk data");
        stream
            .write_all(b"\r\n")
            .expect("failed to write chunk terminator");
    }
    stream
        .write_all(b"1\r\n")
        .expect("failed to write final chunk size");
    let can_finish = request_write(&mut stream, b"x\r\n0\r\n\r\n")
        .expect("chunk data write should succeed or report a peer disconnect");
    if can_finish {
        match stream.flush() {
            Ok(()) => {}
            Err(error) if client_disconnect(error.kind()) => {}
            Err(error) => panic!("failed to flush chunked request: {error}"),
        }
    }

    http_response(&mut stream)
}

/// writes a request fragment and reports expected peer disconnects without hiding other errors.
fn request_write(stream: &mut TcpStream, content: &[u8]) -> std::io::Result<bool> {
    match stream.write_all(content) {
        Ok(()) => Ok(true),
        Err(error) if client_disconnect(error.kind()) => Ok(false),
        Err(error) => Err(error),
    }
}

/// identifies socket errors that mean the server closed its side of the connection.
fn client_disconnect(error_kind: std::io::ErrorKind) -> bool {
    matches!(
        error_kind,
        std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::NotConnected
    )
}

/// verifies `Compiler::match_candidates` across exact matches, single high-score matches,
/// multi-candidate clear winners, ambiguous runner-up failures, and below-threshold misses.
#[test]
fn candidate_matching() {
    let exact = Compiler::match_candidates(
        "alpha",
        vec![
            (PathBuf::from("/tmp/alpha.out"), "alpha".to_string()),
            (PathBuf::from("/tmp/beta.out"), "beta".to_string()),
        ],
    )
    .expect("exact match should succeed");
    assert_eq!(exact.0, PathBuf::from("/tmp/alpha.out"));

    let single = Compiler::match_candidates(
        "shortst_path",
        vec![(
            PathBuf::from("/tmp/shortest_path.out"),
            "shortest_path".to_string(),
        )],
    )
    .expect("single high-score match should succeed");
    assert_eq!(single.0, PathBuf::from("/tmp/shortest_path.out"));

    let clear = Compiler::match_candidates(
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

    let ambiguous = Compiler::match_candidates(
        "problem_a",
        vec![
            (PathBuf::from("/tmp/problem_1.out"), "problem_1".to_string()),
            (PathBuf::from("/tmp/problem_2.out"), "problem_2".to_string()),
        ],
    )
    .expect_err("closely scored runner-up should fail with ambiguity error");
    assert!(ambiguous.to_string().contains("Ambiguous target"));

    let miss = Compiler::match_candidates(
        "zzzzzzzz",
        vec![(PathBuf::from("/tmp/alpha.out"), "alpha".to_string())],
    );
    assert!(miss.is_err());
}

/// verifies `Compiler::rank_riscv` ranks RISC-V C++ targets in expected order and
/// returns `None` for non-cross or non-C++ compiler names.
#[test]
fn riscv_ranking() {
    let riscv64_linux = Compiler::rank_riscv("riscv64-linux-gnu-g++").unwrap();
    let riscv64_elf = Compiler::rank_riscv("riscv64-unknown-elf-g++").unwrap();
    let riscv32_linux = Compiler::rank_riscv("riscv32-linux-gnu-g++").unwrap();
    let riscv32_elf = Compiler::rank_riscv("riscv32-unknown-elf-g++").unwrap();

    assert!(riscv64_linux > riscv64_elf);
    assert!(riscv64_elf > riscv32_linux);
    assert!(riscv32_linux > riscv32_elf);
    assert_eq!(Compiler::rank_riscv("x86_64-linux-gnu-g++"), None);
    assert_eq!(Compiler::rank_riscv("riscv64-linux-gnu-gcc"), None);
    assert_eq!(Compiler::rank_riscv("g++"), None);
}

/// verifies `BuildMetadata` JSON round-trip persistence and `Compiler::stale_source`
/// timestamp comparison when the source file becomes newer than its compiled binary.
#[test]
fn metadata_staleness() {
    let workspace = TempWorkspace::new("argo_int_meta");
    let source = workspace.path.join("sol.cpp");
    fs::write(&source, "int main() { return 0; }\n").unwrap();

    let include_dir = workspace.path.join("include");
    let arguments = BuildArguments::new()
        .file(&source)
        .includes(std::slice::from_ref(&include_dir))
        .cmd("g++")
        .std(20)
        .debug(true)
        .mode("");

    Compiler::write_meta(&arguments, true).expect("writing build metadata should succeed");

    let layout = ProjectLayout::from_source(&source);
    let binary = layout.binary("sol");
    let metadata: BuildMetadata =
        Compiler::read_meta(&binary).expect("reading build metadata should succeed");
    assert_eq!(metadata.source_path, source.canonicalize().unwrap());
    assert_eq!(metadata.compiler, "g++");
    assert_eq!(metadata.std_version, 20);
    assert!(metadata.debug);
    assert!(metadata.sanitizers);
    assert_eq!(metadata.include_dirs, vec![include_dir]);

    let metadata_path = layout.build_meta("sol");
    let raw_json = fs::read_to_string(&metadata_path).unwrap();
    let decoded: BuildMetadata = serde_json::from_str(&raw_json).unwrap();
    assert_eq!(decoded, metadata);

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
    assert_eq!(Compiler::stale_source(&binary), None);

    fs::File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(newer + Duration::from_secs(30))
        .unwrap();
    assert_eq!(
        Compiler::stale_source(&binary),
        Some(source.canonicalize().unwrap())
    );
}

/// verifies `ProblemListener::sanitize_name` and `ProblemListener::short_name` across
/// punctuation runs, empty/punctuation-only fallback, and supported competitive programming URLs.
#[test]
fn listener_names() {
    assert_eq!(ProblemListener::sanitize_name("A --- B!! C", true), "a_b_c");
    assert_eq!(ProblemListener::sanitize_name("!!!---???", true), "problem");
    assert_eq!(
        ProblemListener::sanitize_name("Task_01 Alpha", false),
        "Task_01_Alpha"
    );

    assert_eq!(
        ProblemListener::short_name("https://codeforces.com/contest/1999/problem/A"),
        Some("1999A".to_string())
    );
    assert_eq!(
        ProblemListener::short_name("https://codeforces.com/problemset/problem/1999/B"),
        Some("1999B".to_string())
    );
    assert_eq!(
        ProblemListener::short_name("https://atcoder.jp/contests/abc350/tasks/abc350_a"),
        Some("abc350_a".to_string())
    );
    assert_eq!(
        ProblemListener::short_name("https://cses.fi/problemset/task/1068"),
        Some("1068".to_string())
    );
    assert_eq!(
        ProblemListener::short_name("https://open.kattis.com/problems/hello"),
        Some("hello".to_string())
    );
    assert_eq!(
        ProblemListener::short_name("https://example.org/unknown/123"),
        None
    );
}

/// verifies `ProblemListener::start` end-to-end over TCP for unsupported methods (`405`),
/// oversized `Content-Length` (`413`), oversized chunked bodies (`413`), invalid JSON (`400`),
/// and valid Competitive Companion payloads (`200`) that scaffold source and sample test files.
#[test]
fn listener_requests() {
    let workspace = TempWorkspace::new("argo_int_server");
    let _workspace_guard = CwdGuard::enter(&workspace.path);
    let port = loopback_port();
    let config = Configuration::default();

    let _listener_thread = thread::spawn(move || {
        if let Err(error) = ProblemListener::start(port, false, &config) {
            panic!("problem listener failed: {error:#}");
        }
    });

    let (get_status, _) = raw_request(
        port,
        "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(get_status, 405);

    let (length_status, _) = raw_request(
        port,
        "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 10485761\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(length_status, 413);

    let (chunked_status, _) = oversized_post(port);
    assert_eq!(chunked_status, 413);

    let invalid_body = "{invalid json";
    let invalid_request = format!(
        "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        invalid_body.len(),
        invalid_body
    );
    let (invalid_status, _) = raw_request(port, &invalid_request);
    assert_eq!(invalid_status, 400);

    let valid_payload = r#"{
        "name": "A. Two Sum!!",
        "group": "Codeforces - Round 1",
        "url": "https://codeforces.com/contest/100/problem/A",
        "timeLimit": 1500,
        "memoryLimit": 256,
        "tests": [{"input": "2 3\n", "output": "5\n"}]
    }"#;
    let valid_request = format!(
        "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        valid_payload.len(),
        valid_payload
    );
    let (accepted_status, _) = raw_request(port, &valid_request);
    assert_eq!(accepted_status, 200);

    let problem_dir = workspace.path.join("a_two_sum");
    let cpp_file = problem_dir.join("a_two_sum.cpp");
    let input_file = problem_dir.join(".argo/tests/a_two_sum/in_1.txt");
    let output_file = problem_dir.join(".argo/tests/a_two_sum/out_1.txt");

    assert!(cpp_file.is_file());
    assert_eq!(fs::read_to_string(&input_file).unwrap(), "2 3\n");
    assert_eq!(fs::read_to_string(&output_file).unwrap(), "5\n");
    let cpp_content = fs::read_to_string(&cpp_file).unwrap();
    assert!(cpp_content.contains("Time Limit: 1500 ms"));
    assert!(cpp_content.contains("Memory Limit: 256 MB"));
}

/// verifies `Scaffold::validate_name`, `Scaffold::create` overwrite guards, and
/// `Scaffold::from_parsed` preserving existing `.cpp` solutions.
#[test]
fn scaffold_safety() {
    let workspace = TempWorkspace::new("argo_int_scaffold");
    let _workspace_guard = CwdGuard::enter(&workspace.path);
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

/// verifies `Tester::save_tests` prunes stale `in_*.txt` and `out_*.txt` files when saving a
/// smaller set of test cases.
#[test]
fn case_pruning() {
    let workspace = TempWorkspace::new("argo_int_save_tests");
    let _workspace_guard = CwdGuard::enter(&workspace.path);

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

/// tests classification and retry decisions for listener socket errors.
#[cfg(test)]
mod socket_errors {
    use super::{client_disconnect, startup_retry};
    use std::io::ErrorKind;

    /// expected socket closure errors are recognized.
    #[test]
    fn disconnect_errors() {
        assert!(client_disconnect(ErrorKind::BrokenPipe));
        assert!(client_disconnect(ErrorKind::ConnectionReset));
    }

    /// startup connection errors are retried only when the listener may still be starting.
    #[test]
    fn startup_errors() {
        assert!(startup_retry(ErrorKind::ConnectionRefused));
        assert!(startup_retry(ErrorKind::ConnectionReset));
        assert!(!startup_retry(ErrorKind::PermissionDenied));
    }

    /// unrelated socket errors remain visible to the caller.
    #[test]
    fn other_errors() {
        assert!(!client_disconnect(ErrorKind::PermissionDenied));
        assert!(!client_disconnect(ErrorKind::Other));
    }
}
