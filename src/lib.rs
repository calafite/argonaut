// author: Walter Linhares
// created: 2026-06-21
// modified: 2026-12-19
//! argonaut provides compiler, testing, bundling, and profiling tools for competitive programming.

/// bundles and analyzes C++ source code.
pub mod bundler;
/// command-line parsing and dispatch for the argo executable.
pub mod cli;
/// typed user configuration and configuration-file operations.
pub mod config;
/// compiler, testing, profiling, and workspace operations.
pub mod core;
/// handles HTTP payloads from Competitive Companion.
pub mod parser;
/// shared path, process, terminal, clipboard, and temporary-resource utilities.
pub mod utils;
