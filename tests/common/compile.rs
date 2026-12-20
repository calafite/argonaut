// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19
//! helpers that build and run C++ fixtures for the integration test binaries.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

/// writes, compiles, and executes a C++ fixture, then returns captured standard output.
///
/// the named source and binary live under the supplied workspace directory. compilation
/// or execution failure panics with the child diagnostics and source where useful.
pub fn compile_run(dir: &Path, stem: &str, source: &str) -> String {
    let source_path = dir.join(format!("{stem}.cpp"));
    let binary_path = dir.join(format!("{stem}.out"));
    fs::write(&source_path, source).expect("failed to write C++ test source");
    compile_source(&source_path, &binary_path, stem, source);
    run_binary(&binary_path, stem)
}

/// compiles one C++ fixture and reports compiler output when it fails.
///
/// the caller owns both paths and must ensure the output location is writable.
/// panics when the compiler is unavailable or returns a failure status.
fn compile_source(source_path: &Path, binary_path: &Path, stem: &str, source: &str) {
    let output = Command::new("g++")
        .arg("-std=c++20")
        .arg(source_path)
        .arg("-o")
        .arg(binary_path)
        .output()
        .expect("failed to invoke g++");
    assert!(
        output.status.success(),
        "g++ failed to compile {stem}:\nstdout:\n{}\nstderr:\n{}\nsource:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
        source
    );
}

/// executes a compiled fixture and returns its captured standard output.
///
/// standard error is included in failures so child diagnostics remain visible.
/// panics when the binary cannot run or exits unsuccessfully.
fn run_binary(binary_path: &Path, stem: &str) -> String {
    let output: Output = Command::new(binary_path)
        .output()
        .expect("failed to run compiled C++ test binary");
    assert!(
        output.status.success(),
        "compiled binary {stem} exited with failure:\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}
