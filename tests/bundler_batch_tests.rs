// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-20

mod common;

use argonaut::bundler::{BundleOptions, BundleStrategyKind, Bundler, local_strip::LocalStripper};
use argonaut::config::settings::Configuration;
use argonaut::parser::server::{ListenOptions, ProblemListener};
use common::{CwdGuard, TempWorkspace, compile_run};
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

/// asks the operating system to reserve an available local port.
fn reserve_port() -> u16 {
    let listener =
        TcpListener::bind("127.0.0.1:0").expect("failed to bind ephemeral loopback port");
    listener
        .local_addr()
        .expect("failed to read local socket address")
        .port()
}

/// retries loopback connections until the listener is ready, with a bounded wait.
fn connect_retry(port: u16) -> TcpStream {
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

/// sends a JSON request over loopback and returns the response status and body.
fn post_json(port: u16, json_body: &str) -> (u16, String) {
    let mut stream = connect_retry(port);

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
        .and_then(|token| token.parse::<u16>().ok())
        .unwrap_or_else(|| panic!("invalid HTTP status line: {status_line:?}\n{response}"));
    (code, response)
}

/// verifies local-only branches are removed while alternate production branches remain.
#[test]
fn local_else() {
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

/// verifies non-local branches are kept while alternate debug branches are removed.
#[test]
fn local_negated() {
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

/// verifies nested conditionals do not close an outer removed region and kept regions retain
/// their original structure.
#[test]
fn local_nested() {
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

/// verifies directives inside comments and raw strings are treated as source text.
#[test]
fn local_lexical() {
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

/// verifies stripped output compiles and runs using the production conditional branch.
#[test]
fn local_compiles() {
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

    let stdout = compile_run(&workspace.path, "stripped", &stripped);
    assert_eq!(stdout.trim(), "42:1");
}

/// verifies bundle execution strips local-only code before writing output.
#[test]
fn strip_bundle() {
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
        ..BundleOptions::default()
    };

    let config = Configuration::default();
    Bundler::execute_bundle(&main_cpp, options, &config)
        .expect("Bundler::execute_bundle should succeed");
    let bundled = fs::read_to_string(&out_cpp).unwrap();
    assert!(bundled.contains("helper_fn"));
    assert!(!bundled.contains("local_var"));
    assert!(!bundled.contains("#ifdef LOCAL"));
}

/// verifies problem names are extracted from supported judge URL formats.
#[test]
fn judge_names() {
    assert_eq!(
        ProblemListener::short_name("https://www.codechef.com/problems/flow001"),
        Some("FLOW001".to_string())
    );
    assert_eq!(
        ProblemListener::short_name("https://www.spoj.com/problems/prime1/"),
        Some("PRIME1".to_string())
    );
    assert_eq!(
        ProblemListener::short_name("https://www.luogu.com.cn/problem/p1001"),
        Some("P1001".to_string())
    );
    assert_eq!(
        ProblemListener::short_name("https://qoj.ac/problem/1234"),
        Some("1234".to_string())
    );
    assert_eq!(
        ProblemListener::short_name("https://dmoj.ca/problem/CCC20S1?locale=en"),
        Some("ccc20s1".to_string())
    );
}

/// verifies that the listener stores problems under their shared group and individual names,
/// writes each problem’s test fixtures and exits after the configured batch completes.
#[test]
fn listener_batch() {
    let workspace = TempWorkspace::new("argo_batch_server");

    let _cwd_guard = CwdGuard::enter(&workspace.path);

    let port = reserve_port();

    let config = Configuration::default();

    let options = ListenOptions {
        port,
        short_override: true,
        group_batch: true,
        exit_after_batch: true,
    };

    let server_handle = thread::spawn(move || ProblemListener::start_with(options, &config));

    let first_payload = r#"{
        "name": "A. First Task",
        "group": "Codeforces - Round 950",
        "url": "https://codeforces.com/contest/1980/problem/A",
        "timeLimit": 1000,
        "memoryLimit": 256,
        "tests": [{"input": "1\n", "output": "YES\n"}],
        "batch": {"id": "batch-950", "size": 2}
    }"#;

    let second_payload = r#"{
        "name": "B. Second Task",
        "group": "Codeforces - Round 950",
        "url": "https://codeforces.com/contest/1980/problem/B",
        "timeLimit": 2000,
        "memoryLimit": 512,
        "tests": [{"input": "2\n", "output": "NO\n"}],
        "batch": {"id": "batch-950", "size": 2}
    }"#;

    let (first_status, _) = post_json(port, first_payload);
    assert_eq!(first_status, 200);

    let (second_status, _) = post_json(port, second_payload);
    assert_eq!(second_status, 200);

    let server_result = server_handle
        .join()
        .expect("listener thread should not panic");
    assert!(
        server_result.is_ok(),
        "listener should exit cleanly after batch completion: {server_result:?}"
    );

    let group_dir = workspace.path.join("codeforces_round_950");

    let first_source = group_dir.join("1980A/1980A.cpp");

    let first_input = group_dir.join("1980A/.argo/tests/1980A/in_1.txt");

    let first_output = group_dir.join("1980A/.argo/tests/1980A/out_1.txt");

    let second_source = group_dir.join("1980B/1980B.cpp");

    let second_input = group_dir.join("1980B/.argo/tests/1980B/in_1.txt");

    let second_output = group_dir.join("1980B/.argo/tests/1980B/out_1.txt");
    assert!(first_source.is_file());
    assert!(second_source.is_file());
    assert_eq!(fs::read_to_string(&first_input).unwrap(), "1\n");
    assert_eq!(fs::read_to_string(&first_output).unwrap(), "YES\n");
    assert_eq!(fs::read_to_string(&second_input).unwrap(), "2\n");
    assert_eq!(fs::read_to_string(&second_output).unwrap(), "NO\n");
}
