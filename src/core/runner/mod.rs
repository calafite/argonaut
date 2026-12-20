// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19

//! public runner service, captured execution, and tracing modules.

/// captured subprocess execution and resource measurement.
mod execution;
/// implementation of the public runner service.
mod service;
/// automated GDB crash tracing support for abnormal child exits.
mod tracer;

pub use service::{ExecutionResult, Runner, RunnerFlags};
