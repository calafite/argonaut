// author: Walter Linhares
// created: 2026-06-21
// modified: 2026-12-19
//! command-line parsing and dispatch for Argonaut.

use anyhow::Result;
use clap::builder::styling::{AnsiColor, Effects, Styles};
use clap::{Parser, Subcommand};

use crate::config::settings::Configuration;

pub use super::commands::*;

/// represents the parsed command line and selected subcommand.
#[derive(Parser)]
#[command(name = "argo")]
#[command(version = "0.5.0")]
#[command(about = "High-performance Competitive Programming Toolkit in Rust")]
#[command(
    long_about = "Argonaut (argo) is an integrated CLI toolkit for competitive programmers.\n\
It automates project scaffolding, sandboxed testing, AST-level header bundling,\n\
automated crash stack traces, assembly inspection, and microarchitectural profiling."
)]
#[command(styles = styles())]
pub struct Cli {
    /// parsed subcommand and its arguments.
    #[command(subcommand)]
    pub command: Commands,
}

impl Cli {
    /// dispatches the parsed command, loading configuration only when required and propagating failures.
    pub fn execute(self) -> Result<()> {
        match self.command {
            Commands::Doctor(doctor_args) => doctor_args.execute(),
            Commands::Clean(clean_args) => clean_args.execute(),
            Commands::Config(config_args) => config_args.execute(),
            Commands::Case(case_args) => case_args.execute(),
            configured_command => {
                let configuration = Configuration::load()?;
                match configured_command {
                    Commands::Build(build_args) => build_args.execute(&configuration),
                    Commands::Debug(debug_args) => debug_args.execute(&configuration),
                    Commands::Test(test_args) => test_args.execute(&configuration),
                    Commands::New(new_args) => new_args.execute(&configuration),
                    Commands::Bundle(bundle_args) => bundle_args.execute(&configuration),
                    Commands::Format(format_args) => format_args.execute(),
                    Commands::Peek(peek_args) => peek_args.execute(&configuration),
                    Commands::Listen(listen_args) => listen_args.execute(&configuration),
                    Commands::Profile(profile_args) => profile_args.execute(&configuration),
                    Commands::Stress(stress_args) => stress_args.execute(&configuration),
                    Commands::Interact(interact_args) => interact_args.execute(&configuration),
                    Commands::Compdb(compdb_args) => compdb_args.execute(&configuration),
                    _ => unreachable!(),
                }
            }
        }
    }
}

/// represents the commands available to the user.
#[derive(Subcommand)]
pub enum Commands {
    /// compiles source files with optimized compiler settings.
    #[command(
        about = "Compile a solution in release mode (-O2/O3/Ofast)",
        long_about = "Compile a solution in release mode (-O2/O3/Ofast)

Compiles a C++ or Assembly solution into an optimized binary inside the local `.argo/` cache directory. Enables standard warning diagnostics (-Wall -Wextra -Wshadow) and defines the -DLOCAL preprocessor flag.

EXAMPLES: argo build solution.cpp argo build solution.cpp -m ofast argo build solution.cpp -s 23 -I ../library/include"
    )]
    Build(BuildArgs),

    /// builds source files with debugging and runtime checks.
    #[command(
        about = "Compile with debug symbols & runtime sanitizers",
        long_about = "Compile with debug symbols & runtime sanitizers

Compiles with `-g -O1` alongside AddressSanitizer and UndefinedBehaviorSanitizer (`-fsanitize=address,undefined`). Essential for diagnosing Segfaults, out-of-bounds array accesses, integer overflows, and misaligned pointers.

EXAMPLES: argo debug solution.cpp argo debug solution.cpp -s 23"
    )]
    Debug(DebugArgs),

    /// runs a solution against saved test cases.
    #[command(
        about = "Execute solution against sample and custom test cases",
        long_about = "Execute solution against sample and custom test cases

Executes the target binary against test fixtures in `.argo/tests/<name>/` (`in_*.txt` & `out_*.txt`). If no target is specified, Argonaut automatically selects the most recently compiled binary.

Test execution is sandboxed using Linux Seccomp BPF filters and enforces the memory limit parsed directly from the solution's header comment. If the process crashes, Argonaut uses embedded GDB backtracing to identify the exact line of code that triggered the fault.

EXAMPLES: argo test                       # Auto-selects newest compiled binary argo test A                     # Runs tests for problem 'A' argo test solution.cpp --input  # Forces input from input.txt without prompting argo test A --no-input          # Runs interactively from standard input"
    )]
    Test(TestArgs),

    /// scaffolds a solution workspace and starter source file.
    #[command(
        about = "Scaffold a new solution workspace and directory",
        long_about = "Scaffold a new solution workspace and directory

Creates a dedicated problem directory, scaffolds `<name>.cpp` using the template path configured in `Config.toml` (or generates a boilerplate file), and prepares local caching.

EXAMPLES: argo new A argo new 1900B argo new shortest_paths"
    )]
    New(NewArgs),

    /// combines a multi-file solution into one source file.
    #[command(
        about = "Bundle multi-file solutions into a single monolithic file",
        long_about = "Bundle multi-file solutions into a single monolithic file

Uses Tree-sitter AST parsing to traverse `#include` directives, shakes out unused symbols/templates/classes (Dead Code Elimination), and emits a single submission-ready file. Also supports variable and preprocessor macro minification for byte-limited contests.

EXAMPLES: argo bundle solution.cpp argo bundle solution.cpp -o submit.cpp argo bundle solution.cpp -M -I ~/cplib/include"
    )]
    Bundle(BundleArgs),

    /// formats C++ source with the active style profile.
    #[command(
        about = "Format C++ source files using a CP-optimized profile",
        long_about = "Format C++ source files using a CP-optimized profile

Formats the file using `clang-format`. Searches hierarchically for a local `.clang-format` configuration, falling back to Argonaut's built-in competitive-programming profile (short blocks on single line, bit/stdc++ grouping, lambda compactness).

EXAMPLES: argo format solution.cpp"
    )]
    Format(FormatArgs),

    /// inspects compiler-generated assembly.
    #[command(
        about = "Inspect compiled assembly instructions (-S)",
        long_about = "Inspect compiled assembly instructions (-S)

Outputs the assembly emitted by the compiler. Supports cross-compiling to RISC-V 64 (`--reduced`) to produce compact, readable instructions ideal for verifying SIMD loop auto-vectorization and unrolling without x86 ABI bloat.

EXAMPLES: argo peek solution.cpp argo peek solution.cpp --reduced -m o3 argo peek solution.cpp -o custom.s"
    )]
    Peek(PeekArgs),

    /// starts a local listener for problem payloads.
    #[command(
        about = "Listen for Competitive Companion browser payloads",
        long_about = "Listen for Competitive Companion browser payloads

Launches a local HTTP daemon that listens for problem payloads sent by the Competitive Companion browser extension. When a problem is captured, Argonaut automatically scaffolds the problem directory, parses time and memory limits, and creates all sample test fixtures.

EXAMPLES: argo listen argo listen --port 10045 --short"
    )]
    Listen(ListenArgs),

    /// profiles program performance with available tools.
    #[command(
        about = "Run hardware performance counters and microarchitectural profilers",
        long_about = "Run hardware performance counters and microarchitectural profilers

Profiles your compiled binary across multiple complementary engines: - Linux PMU (perf): Measures IPC, branch mispredictions, and L1 cache miss rates. - Perf Sampling: Identifies exact hotspot functions and machine instruction addresses. - Valgrind Cachegrind: Simulates cache reference locality. - llvm-mca: Static pipeline throughput and hardware bottleneck analysis. - Vectorization Report: Diagnoses missed SIMD optimization passes.

EXAMPLES: argo profile                           # Profiles the newest binary with default input argo profile A -i custom_large_in.txt  # Feeds a custom benchmark input"
    )]
    Profile(ProfileArgs),

    /// checks toolchain and environment availability.
    #[command(
        about = "Check compiler, debugger, profiler, and clipboard toolchain availability",
        long_about = "Check compiler, debugger, profiler, and clipboard toolchain availability

Probes required and optional tools on PATH, reports Linux perf_event_paranoid permissions, and summarizes available clipboard utilities.

EXAMPLES: argo doctor"
    )]
    Doctor(DoctorArgs),

    /// removes regenerable artifacts or cached workspace data.
    #[command(
        about = "Remove regenerable build artifacts or entire `.argo` cache directories",
        long_about = "Remove regenerable build artifacts or entire `.argo` cache directories

By default removes compiled binaries, assembly files, error logs, metadata, and helper scripts inside `.argo/` while preserving saved test suites and profile baselines.

EXAMPLES: argo clean argo clean --dry-run argo clean --all --recursive"
    )]
    Clean(CleanArgs),

    /// creates or reports the active configuration.
    #[command(
        about = "Initialize, locate, or inspect the active `Config.toml`",
        long_about = "Initialize, locate, or inspect the active `Config.toml`

EXAMPLES: argo config argo config --path argo config --init argo config --init --force"
    )]
    Config(ConfigArgs),

    /// manages saved test cases.
    #[command(
        about = "Add, list, or remove saved test cases for a problem",
        long_about = "Add, list, or remove saved test cases for a problem

EXAMPLES: argo case add -i in.txt -o out.txt argo case ls A argo case rm 2 A"
    )]
    Case(CaseArgs),

    /// compares a candidate with a reference using generated tests.
    #[command(
        about = "Stress-test a solution against a brute-force reference and generator",
        long_about = "Stress-test a solution against a brute-force reference and generator

Compiles `.cpp`/`.s`/`.asm` inputs if needed, runs randomized seeds concurrently across worker threads, and optionally saves the lowest failing counterexample into `.argo/tests/<solution>/`.

EXAMPLES: argo stress sol.cpp brute.cpp gen.cpp argo stress sol.cpp brute.cpp gen.cpp --cases 500 -j 4 --time-limit 1000"
    )]
    Stress(StressArgs),

    /// runs a solution against an interactive judge.
    #[command(
        about = "Run an interactive solution against an interactor judge over piped stdio",
        long_about = "Run an interactive solution against an interactor judge over piped stdio

Connects the sandboxed solution and interactor processes line-by-line, prints a live transcript (`>` solution, `<` judge), and enforces wall-clock timeout.

EXAMPLES: argo interact sol.cpp interactor.cpp argo interact sol.cpp interactor.cpp --time-limit 2000 --args 42"
    )]
    Interact(InteractArgs),

    /// generates a compilation database for analysis tools.
    #[command(
        about = "Generate a `compile_commands.json` database for LSP and clangd integration",
        long_about = "Generate a `compile_commands.json` database for LSP and clangd integration

Recursively scans the workspace for `.cpp` translation units (skipping `.git`, `.argo`, and `target`) and writes Clang compilation database entries using the active compiler, standard, warning flags, and resolved include paths.

EXAMPLES: argo compdb argo compdb --dir ./contests -o ./compile_commands.json"
    )]
    Compdb(CompdbArgs),
}

/// creates terminal styles for help and diagnostic output.
fn styles() -> Styles {
    Styles::styled()
        .header(AnsiColor::Yellow.on_default() | Effects::BOLD)
        .usage(AnsiColor::Green.on_default() | Effects::BOLD)
        .literal(AnsiColor::Cyan.on_default() | Effects::BOLD)
        .placeholder(AnsiColor::Green.on_default())
        .error(AnsiColor::Red.on_default() | Effects::BOLD)
        .valid(AnsiColor::Cyan.on_default() | Effects::BOLD)
        .invalid(AnsiColor::Yellow.on_default() | Effects::BOLD)
}
