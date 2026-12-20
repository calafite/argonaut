// author: Walter Linhares
// created: 2026-06-21
// modified: 2026-12-19
//! shared filesystem, process, terminal, and temporary-resource helpers.

/// system clipboard integration utilities.
pub mod clipboard;
/// path expansion, workspace layout, and include-directory helpers.
pub mod paths;
/// process lookup, quoting, and timeout execution utilities.
pub mod process;
/// RAII temporary file, directory, and atomic-write utilities.
pub mod temp;
/// terminal UI formatting helpers.
pub mod ui;
