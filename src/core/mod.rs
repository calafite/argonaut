// author: Walter Linhares
// created: 2026-06-21
// modified: 2026-12-19
//! core operations used by the CLI and library clients.

/// saved test case management (`argo case`) for adding, listing, and removing fixtures.
pub mod cases;
/// cache cleanup service for `.argo` artifacts and test directories.
pub mod clean;
/// generates compilation databases for C and C++ analysis tools.
pub mod compdb;
/// handles C++ and assembly compilation, metadata tracking, and cross-compiler resolution.
pub mod compiler;
/// toolchain and environment diagnostics for `argo doctor`.
pub mod doctor;
/// formats C++ source through the configured formatter.
pub mod formatter;
/// interactive solution-to-judge pipe relay and verdict classification for `argo interact`.
pub mod interact;
/// precompiled header (`<bits/stdc++.h>`) detection, caching, and compilation.
pub mod pch;
/// hardware performance counter and microarchitectural profiling.
pub mod profiler;
/// sandboxed process execution, timeout enforcement, and crash tracing.
pub mod runner;
/// filters system calls with seccomp and BPF on Linux for untrusted executions.
pub mod sandbox;
/// problem workspace scaffolding from templates or Competitive Companion payloads.
pub mod scaffold;
/// concurrent differential stress testing against a brute-force reference.
pub mod stress;
/// automated sample test execution and verdict classification.
pub mod tester;
