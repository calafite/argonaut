// author: Walter Linhares
// created: 2026-12-07
// modified: 2026-12-19
//! profiler API and index of its private implementation modules.

/// owns embedded Python package materialization.
mod bundle;
/// resolves compiler metadata and profiler build settings.
mod context;
/// parses the profiler output protocol.
mod protocol;
/// provides the public profiler service and options.
mod service;
/// persists snapshots and compares metric trends.
mod snapshot;
/// verifies profiler context and runtime behavior.
#[cfg(test)]
mod tests;

pub use service::{ProfileOptions, Profiler};
pub use snapshot::{MetricTrend, ProfileSnapshot, classify_delta};
