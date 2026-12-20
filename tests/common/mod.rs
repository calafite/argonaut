// author: Walter Linhares
// created: 2026-12-07
// modified: 2026-12-19
//! shared fixtures for the integration test binaries.
//!
//! this file is an index only. each integration binary compiles its own copy and uses a
//! subset, so unused items are allowed here instead of on every declaration.

/// builds and runs C++ fixtures.
#[allow(dead_code)]
mod compile;
/// serializes current-directory changes between parallel tests.
#[allow(dead_code)]
mod cwd;
/// owns temporary workspace directories.
#[allow(dead_code)]
mod workspace;

/// unit tests for the fixtures above.
#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub use compile::compile_run;
#[allow(unused_imports)]
pub use cwd::CwdGuard;
#[allow(unused_imports)]
pub use workspace::TempWorkspace;
