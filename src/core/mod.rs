/// Saved test case management (`argo case`) for adding, listing, and removing fixtures.
pub mod cases;
/// Cache cleanup service for `.argo` artifacts and test directories.
pub mod clean;
/// Clang compilation database (`compile_commands.json`) generation service (`argo compdb`).
pub mod compdb;
/// C++ and assembly compilation, metadata tracking, and cross-compiler resolution.
pub mod compiler;
/// Toolchain and environment diagnostics service (`argo doctor`).
pub mod doctor;
/// C++ source formatting integration via `clang-format`.
pub mod formatter;
/// Interactive solution-vs-judge pipe relay and verdict classification (`argo interact`).
pub mod interact;
/// Precompiled header (`<bits/stdc++.h>`) detection, caching, and compilation service.
pub mod pch;
/// Microarchitectural and hardware performance counter profiling.
pub mod profiler;
/// Sandboxed process execution, timeout enforcement, and crash tracing.
pub mod runner;
/// Linux Seccomp BPF syscall filtering for untrusted executions.
pub mod sandbox;
/// Problem workspace scaffolding from templates or Competitive Companion payloads.
pub mod scaffold;
/// Concurrent differential stress testing against a brute-force reference (`argo stress`).
pub mod stress;
/// Automated sample test suite execution and verdict classification.
pub mod tester;
