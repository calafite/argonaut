use anyhow::Result;
use clap::builder::styling::{AnsiColor, Effects, Styles};
use clap::{Args, Parser, Subcommand, ValueHint};
use std::path::PathBuf;

use crate::bundler::{BundleOptions, BundleStrategyKind, Bundler};
use crate::config::settings::{ConfigManager, Configuration};
use crate::core::cases::CaseManager;
use crate::core::clean::Cleaner;
use crate::core::compdb::CompDb;
use crate::core::compiler::{Compiler, PeekOptions};
use crate::core::doctor::Doctor;
use crate::core::formatter::Formatter;
use crate::core::interact::{InteractConfig, Interactor};
use crate::core::profiler::{ProfileOptions, Profiler};
use crate::core::scaffold::Scaffold;
use crate::core::stress::{StressConfig, StressTester};
use crate::core::tester::{TestOptions, Tester};
use crate::parser::server::{ListenOptions, ProblemListener};

/// Top-level Argonaut CLI parser dispatching subcommands.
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
    /// Selected subcommand and its parsed arguments.
    #[command(subcommand)]
    pub command: Commands,
}

impl Cli {
    /// Dispatches the parsed subcommand against the active configuration.
    pub fn execute(self) -> Result<()> {
        match self.command {
            Commands::Doctor(args) => args.execute(),
            Commands::Clean(args) => args.execute(),
            Commands::Config(args) => args.execute(),
            Commands::Case(args) => args.execute(),
            other => {
                let config = Configuration::load()?;
                match other {
                    Commands::Build(args) => args.execute(&config),
                    Commands::Debug(args) => args.execute(&config),
                    Commands::Test(args) => args.execute(&config),
                    Commands::New(args) => args.execute(&config),
                    Commands::Bundle(args) => args.execute(&config),
                    Commands::Format(args) => args.execute(),
                    Commands::Peek(args) => args.execute(&config),
                    Commands::Listen(args) => args.execute(&config),
                    Commands::Profile(args) => args.execute(&config),
                    Commands::Stress(args) => args.execute(&config),
                    Commands::Interact(args) => args.execute(&config),
                    Commands::Compdb(args) => args.execute(&config),
                    Commands::Doctor(_)
                    | Commands::Clean(_)
                    | Commands::Config(_)
                    | Commands::Case(_) => {
                        unreachable!()
                    }
                }
            }
        }
    }
}

/// Available `argo` subcommands.
#[derive(Subcommand)]
pub enum Commands {
    /// Compile a solution in release mode (-O2/O3/Ofast)
    ///
    /// Compiles a C++ or Assembly solution into an optimized binary inside the local
    /// `.argo/` cache directory. Enables standard warning diagnostics (-Wall -Wextra -Wshadow)
    /// and defines the -DLOCAL preprocessor flag.
    ///
    /// EXAMPLES:
    ///   argo build solution.cpp
    ///   argo build solution.cpp -m ofast
    ///   argo build solution.cpp -s 23 -I ../library/include
    Build(BuildArgs),

    /// Compile with debug symbols & runtime sanitizers
    ///
    /// Compiles with `-g -O1` alongside AddressSanitizer and UndefinedBehaviorSanitizer
    /// (`-fsanitize=address,undefined`). Essential for diagnosing Segfaults, out-of-bounds
    /// array accesses, integer overflows, and misaligned pointers.
    ///
    /// EXAMPLES:
    ///   argo debug solution.cpp
    ///   argo debug solution.cpp -s 23
    Debug(DebugArgs),

    /// Execute solution against sample and custom test cases
    ///
    /// Executes the target binary against test fixtures in `.argo/tests/<name>/` (`in_*.txt` & `out_*.txt`).
    /// If no target is specified, Argonaut automatically selects the most recently compiled binary.
    ///
    /// Test execution is sandboxed using Linux Seccomp BPF filters and enforces the memory limit
    /// parsed directly from the solution's header comment. If the process crashes, Argonaut uses
    /// embedded GDB backtracing to identify the exact line of code that triggered the fault.
    ///
    /// EXAMPLES:
    ///   argo test                       # Auto-selects newest compiled binary
    ///   argo test A                     # Runs tests for problem 'A'
    ///   argo test solution.cpp --input  # Forces input from input.txt without prompting
    ///   argo test A --no-input          # Runs interactively from standard input
    Test(TestArgs),

    /// Scaffold a new solution workspace and directory
    ///
    /// Creates a dedicated problem directory, scaffolds `<name>.cpp` using the template
    /// path configured in `Config.toml` (or generates a boilerplate file), and prepares
    /// local caching.
    ///
    /// EXAMPLES:
    ///   argo new A
    ///   argo new 1900B
    ///   argo new shortest_paths
    New(NewArgs),

    /// Bundle multi-file solutions into a single monolithic file
    ///
    /// Uses Tree-sitter AST parsing to traverse `#include` directives, shakes out unused
    /// symbols/templates/classes (Dead Code Elimination), and emits a single submission-ready
    /// file. Also supports variable and preprocessor macro minification for byte-limited contests.
    ///
    /// EXAMPLES:
    ///   argo bundle solution.cpp
    ///   argo bundle solution.cpp -o submit.cpp
    ///   argo bundle solution.cpp -M -I ~/cplib/include
    Bundle(BundleArgs),

    /// Format C++ source files using a CP-optimized profile
    ///
    /// Formats the file using `clang-format`. Searches hierarchically for a local `.clang-format`
    /// configuration, falling back to Argonaut's built-in competitive-programming profile
    /// (short blocks on single line, bit/stdc++ grouping, lambda compactness).
    ///
    /// EXAMPLES:
    ///   argo format solution.cpp
    Format(FormatArgs),

    /// Inspect compiled assembly instructions (-S)
    ///
    /// Outputs the assembly emitted by the compiler. Supports cross-compiling to RISC-V 64
    /// (`--reduced`) to produce compact, readable instructions ideal for verifying SIMD
    /// loop auto-vectorization and unrolling without x86 ABI bloat.
    ///
    /// EXAMPLES:
    ///   argo peek solution.cpp
    ///   argo peek solution.cpp --reduced -m o3
    ///   argo peek solution.cpp -o custom.s
    Peek(PeekArgs),

    /// Listen for Competitive Companion browser payloads
    ///
    /// Launches a local HTTP daemon that listens for problem payloads sent by the Competitive
    /// Companion browser extension. When a problem is captured, Argonaut automatically scaffolds
    /// the problem directory, parses time and memory limits, and creates all sample test fixtures.
    ///
    /// EXAMPLES:
    ///   argo listen
    ///   argo listen --port 10045 --short
    Listen(ListenArgs),

    /// Run hardware performance counters and microarchitectural profilers
    ///
    /// Profiles your compiled binary across multiple complementary engines:
    ///   - Linux PMU (perf): Measures IPC, branch mispredictions, and L1 cache miss rates.
    ///   - Perf Sampling: Identifies exact hotspot functions and machine instruction addresses.
    ///   - Valgrind Cachegrind: Simulates cache reference locality.
    ///   - llvm-mca: Static pipeline throughput and hardware bottleneck analysis.
    ///   - Vectorization Report: Diagnoses missed SIMD optimization passes.
    ///
    /// EXAMPLES:
    ///   argo profile                           # Profiles the newest binary with default input
    ///   argo profile A -i custom_large_in.txt  # Feeds a custom benchmark input
    Profile(ProfileArgs),

    /// Check compiler, debugger, profiler, and clipboard toolchain availability
    ///
    /// Probes required and optional tools on PATH, reports Linux perf_event_paranoid
    /// permissions, and summarizes available clipboard utilities.
    ///
    /// EXAMPLES:
    ///   argo doctor
    Doctor(DoctorArgs),

    /// Remove regenerable build artifacts or entire `.argo` cache directories
    ///
    /// By default removes compiled binaries, assembly files, error logs, metadata, and
    /// helper scripts inside `.argo/` while preserving saved test suites and profile baselines.
    ///
    /// EXAMPLES:
    ///   argo clean
    ///   argo clean --dry-run
    ///   argo clean --all --recursive
    Clean(CleanArgs),

    /// Initialize, locate, or inspect the active `Config.toml`
    ///
    /// EXAMPLES:
    ///   argo config
    ///   argo config --path
    ///   argo config --init
    ///   argo config --init --force
    Config(ConfigArgs),

    /// Add, list, or remove saved test cases for a problem
    ///
    /// EXAMPLES:
    ///   argo case add -i in.txt -o out.txt
    ///   argo case ls A
    ///   argo case rm 2 A
    Case(CaseArgs),

    /// Stress-test a solution against a brute-force reference and generator
    ///
    /// Compiles `.cpp`/`.s`/`.asm` inputs if needed, runs randomized seeds concurrently
    /// across worker threads, and optionally saves the lowest failing counterexample
    /// into `.argo/tests/<solution>/`.
    ///
    /// EXAMPLES:
    ///   argo stress sol.cpp brute.cpp gen.cpp
    ///   argo stress sol.cpp brute.cpp gen.cpp --cases 500 -j 4 --time-limit 1000
    Stress(StressArgs),

    /// Run an interactive solution against an interactor judge over piped stdio
    ///
    /// Connects the sandboxed solution and interactor processes line-by-line, prints
    /// a live transcript (`>` solution, `<` judge), and enforces wall-clock timeout.
    ///
    /// EXAMPLES:
    ///   argo interact sol.cpp interactor.cpp
    ///   argo interact sol.cpp interactor.cpp --time-limit 2000 --args 42
    Interact(InteractArgs),

    /// Generate a `compile_commands.json` database for LSP and clangd integration
    ///
    /// Recursively scans the workspace for `.cpp` translation units (skipping `.git`,
    /// `.argo`, and `target`) and writes Clang compilation database entries using the
    /// active compiler, standard, warning flags, and resolved include paths.
    ///
    /// EXAMPLES:
    ///   argo compdb
    ///   argo compdb --dir ./contests -o ./compile_commands.json
    Compdb(CompdbArgs),
}

/// Arguments for the `argo build` subcommand.
#[derive(Args)]
pub struct BuildArgs {
    /// Source file to compile (.cpp, .s, or .asm)
    #[arg(value_hint = ValueHint::FilePath)]
    pub file: PathBuf,

    /// Additional include directories passed via -I (repeatable)
    #[arg(short = 'I', long = "include")]
    pub include_dirs: Vec<String>,

    /// C++ Standard version [default: 20] (e.g. 17, 20, 23)
    #[arg(short = 's', long = "std")]
    pub std: Option<u32>,

    /// Optimization profile: 'default' (-O2), 'o3' (-O3), or 'ofast' (-O3 -ffast-math)
    #[arg(short = 'm', long = "mode")]
    pub mode: Option<String>,

    /// Enable `<bits/stdc++.h>` precompiled header caching for this build
    #[arg(long, conflicts_with = "no_pch")]
    pub pch: bool,

    /// Disable precompiled header caching even if enabled in configuration
    #[arg(long)]
    pub no_pch: bool,
}

impl BuildArgs {
    /// Executes the `build` subcommand using the resolved configuration.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        let pch_override = resolve_pch_override(self.pch, self.no_pch);
        Compiler::execute_build_with_pch(
            &self.file,
            &self.include_dirs,
            self.std,
            self.mode.as_deref(),
            pch_override,
            config,
        )
    }
}

/// Arguments for the `argo debug` subcommand.
#[derive(Args)]
pub struct DebugArgs {
    /// Source file to compile with debug flags and runtime sanitizers
    #[arg(value_hint = ValueHint::FilePath)]
    pub file: PathBuf,

    /// Additional include directories passed via -I (repeatable)
    #[arg(short = 'I', long = "include")]
    pub include_dirs: Vec<String>,

    /// C++ Standard version [default: 20] (e.g. 17, 20, 23)
    #[arg(short = 's', long = "std")]
    pub std: Option<u32>,

    /// Enable `<bits/stdc++.h>` precompiled header caching for this build
    #[arg(long, conflicts_with = "no_pch")]
    pub pch: bool,

    /// Disable precompiled header caching even if enabled in configuration
    #[arg(long)]
    pub no_pch: bool,
}

impl DebugArgs {
    /// Executes the `debug` subcommand using the resolved configuration.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        let pch_override = resolve_pch_override(self.pch, self.no_pch);
        Compiler::execute_debug_with_pch(
            &self.file,
            &self.include_dirs,
            self.std,
            pch_override,
            config,
        )
    }
}

/// Arguments for the `argo test` subcommand.
#[derive(Args)]
pub struct TestArgs {
    /// Target binary or problem name (e.g. 'A', '1900B', 'solution.cpp').
    /// If omitted, the most recently compiled binary is automatically selected.
    #[arg(value_hint = ValueHint::FilePath)]
    pub target: Option<String>,

    /// Force feeding input from input.txt without prompting
    #[arg(long, conflicts_with = "no_input")]
    pub input: bool,

    /// Force interactive manual terminal input, skipping input.txt
    #[arg(long)]
    pub no_input: bool,

    /// Absolute/relative tolerance for floating-point output comparison
    #[arg(long)]
    pub eps: Option<f64>,

    /// Ignore ASCII case differences when comparing output tokens
    #[arg(long)]
    pub ignore_case: bool,

    /// Custom checker (`.cpp` source or compiled executable) receiving `<in> <actual> <expected>`
    #[arg(long, value_hint = ValueHint::FilePath)]
    pub checker: Option<PathBuf>,

    /// Run only the test case matching this ID
    #[arg(long)]
    pub case: Option<String>,

    /// Rebuild stale binaries automatically before running tests
    #[arg(short = 'r', long)]
    pub rebuild: bool,
}

impl TestArgs {
    /// Executes the `test` subcommand using `config` and parsed test options.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        let options = TestOptions {
            eps: self.eps,
            ignore_case: self.ignore_case,
            checker: self.checker,
            case_filter: self.case,
            rebuild: self.rebuild,
        };
        Tester::execute_test_with_options(
            self.target.as_deref(),
            self.input,
            self.no_input,
            options,
            config,
        )
    }
}

/// Arguments for the `argo new` subcommand.
#[derive(Args)]
pub struct NewArgs {
    /// Problem code or file name (e.g. 'A', '1899A', 'dp_knapsack')
    pub name: String,

    /// Overwrite an existing `<name>.cpp` file if it already exists
    #[arg(short, long)]
    pub force: bool,
}

impl NewArgs {
    /// Executes the `new` subcommand using the resolved configuration.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        Scaffold::execute_new(&self.name, self.force, config)
    }
}

/// Arguments for the `argo bundle` subcommand.
#[derive(Args)]
pub struct BundleArgs {
    /// Entry point C++ source file containing `main()`
    #[arg(value_hint = ValueHint::FilePath)]
    pub file: PathBuf,

    /// Destination path for the bundled output (default: `<stem>_bundled.cpp`)
    #[arg(short, long)]
    pub out: Option<PathBuf>,

    /// Directory paths to search when resolving custom `#include` headers
    #[arg(short = 'I', long = "include")]
    pub include_dirs: Vec<String>,

    /// Aggressively compress and minify identifiers using preprocessor macros
    #[arg(short = 'M', long)]
    pub minify: bool,

    /// Header bundling strategy to apply (`tree-sitter` or `topological`)
    #[arg(long, value_enum, default_value_t = BundleStrategyKind::TreeSitter)]
    pub strategy: BundleStrategyKind,

    /// Verify bundled C++ syntax with `-fsyntax-only` before writing the output
    #[arg(long)]
    pub verify: bool,

    /// Strip `#ifdef LOCAL` / `#ifndef LOCAL` debug blocks from the bundled output
    #[arg(long)]
    pub strip_local: bool,

    /// Copy the final bundled source code to the system clipboard
    #[arg(long)]
    pub copy: bool,
}

impl BundleArgs {
    /// Executes the `bundle` subcommand using the resolved configuration.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        let options = BundleOptions {
            out: self.out,
            include_dirs: self.include_dirs,
            minify: self.minify,
            strategy: self.strategy,
            verify: self.verify,
            strip_local: self.strip_local,
            copy: self.copy,
        };
        Bundler::execute_bundle(&self.file, options, config)
    }
}

/// Arguments for the `argo format` subcommand.
#[derive(Args)]
pub struct FormatArgs {
    /// C++ file to format
    #[arg(value_hint = ValueHint::FilePath)]
    pub file: PathBuf,
}

impl FormatArgs {
    /// Executes the `format` subcommand.
    pub fn execute(self) -> Result<()> {
        Formatter::execute_format(&self.file)
    }
}

/// Arguments for the `argo peek` subcommand.
#[derive(Args)]
pub struct PeekArgs {
    /// C++ source file to compile to assembly
    #[arg(value_hint = ValueHint::FilePath)]
    pub file: PathBuf,

    /// Custom output destination path (default: `<stem>.s`)
    #[arg(short, long)]
    pub out: Option<PathBuf>,

    /// Keep debug symbol directives and comments in the assembly output
    #[arg(long)]
    pub debug: bool,

    /// Cross-compile to RISC-V 64 for minimal, human-readable assembly instructions
    #[arg(long)]
    pub reduced: bool,

    /// Additional include directories passed via -I (repeatable)
    #[arg(short = 'I', long = "include")]
    pub include_dirs: Vec<String>,

    /// C++ Standard version [default: 20] (e.g. 17, 20, 23)
    #[arg(short = 's', long = "std")]
    pub std: Option<u32>,

    /// Optimization profile: 'default' (-O2), 'o3' (-O3), or 'ofast' (-O3 -ffast-math)
    #[arg(short = 'm', long = "mode")]
    pub mode: Option<String>,

    /// Strip noisy assembler metadata directives and collapse blank lines
    #[arg(long)]
    pub clean: bool,

    /// Demangle C++ symbols in emitted assembly via `c++filt`
    #[arg(long)]
    pub demangle: bool,

    /// Compare emitted assembly against another optimization mode (e.g. `o3`, `ofast`)
    #[arg(long, value_name = "MODE")]
    pub compare: Option<String>,
}

impl PeekArgs {
    /// Executes the `peek` subcommand using the resolved configuration.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        let options = PeekOptions {
            out: self.out.as_deref(),
            debug: self.debug,
            reduced: self.reduced,
            clean: self.clean,
            demangle: self.demangle,
            compare: self.compare.as_deref(),
            include_dirs: &self.include_dirs,
            std: self.std,
            mode: self.mode.as_deref(),
        };
        Compiler::execute_peek_with_options(&self.file, options, config)
    }
}

/// Arguments for the `argo listen` subcommand.
#[derive(Args)]
pub struct ListenArgs {
    /// Port to listen on for incoming Competitive Companion HTTP requests
    #[arg(short, long, default_value_t = 10045)]
    pub port: u16,

    /// Extract short problem codes from URLs (e.g. '1900A') rather than full problem names
    #[arg(short, long)]
    pub short: bool,

    /// Nest batched contest problems inside a sanitized contest group subdirectory
    #[arg(long)]
    pub group_batch: bool,

    /// Stop the listener automatically after receiving the final problem in a batch
    #[arg(long)]
    pub exit_after_batch: bool,
}

impl ListenArgs {
    /// Executes the `listen` subcommand using the resolved configuration.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        let options = ListenOptions {
            port: self.port,
            short_override: self.short,
            group_batch: self.group_batch,
            exit_after_batch: self.exit_after_batch,
        };
        ProblemListener::execute_listen_with_options(options, config)
    }
}

/// Arguments for the `argo profile` subcommand.
#[derive(Args)]
pub struct ProfileArgs {
    /// Binary or problem name to profile (defaults to the newest compiled binary)
    #[arg(value_hint = ValueHint::FilePath)]
    pub target: Option<String>,

    /// Path to an input file or directory of test cases to benchmark against
    #[arg(short, long)]
    pub input: Option<String>,

    /// Save collected profile metrics as a named snapshot under `.argo/profiles/<target>/`
    #[arg(long, value_name = "NAME")]
    pub save: Option<String>,

    /// Compare collected profile metrics against a previously saved snapshot
    #[arg(long, value_name = "NAME")]
    pub diff: Option<String>,
}

impl ProfileArgs {
    /// Executes the `profile` subcommand using the resolved configuration.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        let options = ProfileOptions {
            target: self.target.as_deref(),
            input: self.input.as_deref(),
            save: self.save.as_deref(),
            diff: self.diff.as_deref(),
        };
        Profiler::execute_profile_with_options(options, config)
    }
}

/// Arguments for the `argo doctor` subcommand.
#[derive(Args)]
pub struct DoctorArgs;

impl DoctorArgs {
    /// Executes the `doctor` subcommand.
    pub fn execute(self) -> Result<()> {
        Doctor::execute_doctor()
    }
}

/// Arguments for the `argo clean` subcommand.
#[derive(Args)]
pub struct CleanArgs {
    /// Delete entire `.argo` directories, including saved tests and profile baselines
    #[arg(long)]
    pub all: bool,

    /// Recursively discover `.argo` caches in nested subdirectories
    #[arg(short = 'r', long)]
    pub recursive: bool,

    /// Preview removable caches and byte counts without deleting files
    #[arg(long)]
    pub dry_run: bool,
}

impl CleanArgs {
    /// Executes the `clean` subcommand.
    pub fn execute(self) -> Result<()> {
        Cleaner::execute_clean(self.all, self.recursive, self.dry_run)
    }
}

/// Arguments for the `argo config` subcommand.
#[derive(Args)]
pub struct ConfigArgs {
    /// Create a default `Config.toml` at the platform configuration path
    #[arg(long)]
    pub init: bool,

    /// Print the resolved `Config.toml` filesystem path
    #[arg(long)]
    pub path: bool,

    /// Display the active configuration serialized as TOML
    #[arg(long)]
    pub show: bool,

    /// Overwrite an existing `Config.toml` when used with `--init`
    #[arg(short = 'f', long)]
    pub force: bool,
}

impl ConfigArgs {
    /// Executes the `config` subcommand.
    pub fn execute(self) -> Result<()> {
        ConfigManager::execute_config(self.init, self.path, self.show, self.force)
    }
}

/// Arguments for the `argo case` subcommand.
#[derive(Args)]
pub struct CaseArgs {
    /// Test case management action to execute.
    #[command(subcommand)]
    pub command: CaseSubcommand,
}

impl CaseArgs {
    /// Executes the selected `case` subcommand.
    pub fn execute(self) -> Result<()> {
        match self.command {
            CaseSubcommand::Add {
                target,
                input,
                output,
            } => CaseManager::execute_add(target.as_deref(), input.as_deref(), output.as_deref()),
            CaseSubcommand::Ls { target } => CaseManager::execute_ls(target.as_deref()),
            CaseSubcommand::Rm { id, target } => CaseManager::execute_rm(target.as_deref(), &id),
        }
    }
}

/// Subcommands under `argo case` for managing saved test fixtures.
#[derive(Subcommand)]
pub enum CaseSubcommand {
    /// Add a new numbered test case from files or stdin
    Add {
        /// Target binary or problem name (defaults to newest compiled binary)
        #[arg(value_hint = ValueHint::FilePath)]
        target: Option<String>,

        /// Path to an input fixture file (reads from stdin when omitted)
        #[arg(short = 'i', long = "input", value_hint = ValueHint::FilePath)]
        input: Option<PathBuf>,

        /// Path to an expected output file (writes empty output when omitted)
        #[arg(short = 'o', long = "output", value_hint = ValueHint::FilePath)]
        output: Option<PathBuf>,
    },
    /// List saved test cases with sizes and output previews
    Ls {
        /// Target binary or problem name (defaults to newest compiled binary)
        #[arg(value_hint = ValueHint::FilePath)]
        target: Option<String>,
    },
    /// Remove a saved test case by ID
    Rm {
        /// Test case ID to remove (e.g. '1', '2')
        id: String,

        /// Target binary or problem name (defaults to newest compiled binary)
        #[arg(value_hint = ValueHint::FilePath)]
        target: Option<String>,
    },
}

/// Arguments for the `argo stress` subcommand.
#[derive(Args)]
pub struct StressArgs {
    /// Candidate solution source file or compiled executable
    #[arg(value_hint = ValueHint::FilePath)]
    pub solution: PathBuf,

    /// Brute-force reference source file or compiled executable
    #[arg(value_hint = ValueHint::FilePath)]
    pub brute: PathBuf,

    /// Test generator source file or compiled executable accepting a 1-based seed argument
    #[arg(value_hint = ValueHint::FilePath)]
    pub generator: PathBuf,

    /// Number of generated stress cases to execute
    #[arg(long, default_value_t = 100)]
    pub cases: usize,

    /// Number of concurrent worker threads (defaults to host CPU parallelism)
    #[arg(short = 'j', long)]
    pub jobs: Option<usize>,

    /// Per-case wall-clock time limit in milliseconds for the candidate solution
    #[arg(long)]
    pub time_limit: Option<u64>,

    /// Memory limit in megabytes enforced on the candidate solution
    #[arg(long)]
    pub memory_limit: Option<usize>,

    /// Absolute/relative tolerance for floating-point output comparison
    #[arg(long)]
    pub eps: Option<f64>,

    /// Ignore ASCII case differences when comparing output tokens
    #[arg(long)]
    pub ignore_case: bool,

    /// Custom checker (`.cpp` source or compiled executable) receiving `<in> <actual> <expected>`
    #[arg(long, value_hint = ValueHint::FilePath)]
    pub checker: Option<PathBuf>,

    /// Do not save a failing counterexample into `.argo/tests/<solution>/`
    #[arg(long)]
    pub no_save: bool,
}

impl StressArgs {
    /// Executes the `stress` subcommand using `config` and parsed stress options.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        let jobs = self.jobs.unwrap_or_else(default_worker_count);
        let stress_config = StressConfig {
            solution: self.solution,
            brute: self.brute,
            generator: self.generator,
            checker: self.checker,
            cases: self.cases,
            jobs,
            time_limit_ms: self.time_limit,
            memory_limit_mb: self.memory_limit,
            eps: self.eps,
            ignore_case: self.ignore_case,
            save: !self.no_save,
        };
        StressTester::execute_stress(stress_config, config)
    }
}

/// Arguments for the `argo interact` subcommand.
#[derive(Args)]
pub struct InteractArgs {
    /// Candidate solution source file or compiled executable
    #[arg(value_hint = ValueHint::FilePath)]
    pub solution: PathBuf,

    /// Interactor judge source file or compiled executable
    #[arg(value_hint = ValueHint::FilePath)]
    pub interactor: PathBuf,

    /// Wall-clock timeout in milliseconds before terminating both processes
    #[arg(long, default_value_t = 5000)]
    pub time_limit: u64,

    /// Memory limit in megabytes enforced on the candidate solution
    #[arg(long)]
    pub memory_limit: Option<usize>,

    /// Suppress live `>` / `<` transcript output during interaction
    #[arg(short = 'q', long)]
    pub quiet: bool,

    /// Argument forwarded to the interactor executable (repeatable)
    #[arg(long = "args", allow_hyphen_values = true)]
    pub args: Vec<String>,
}

impl InteractArgs {
    /// Executes the `interact` subcommand using `config` and parsed interaction options.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        let interact_config = InteractConfig {
            solution: self.solution,
            interactor: self.interactor,
            time_limit_ms: self.time_limit,
            memory_limit_mb: self.memory_limit,
            quiet: self.quiet,
            interactor_args: self.args,
        };
        Interactor::execute_interact(interact_config, config)
    }
}

/// Arguments for the `argo compdb` subcommand.
#[derive(Args)]
pub struct CompdbArgs {
    /// Root workspace directory to scan recursively for `.cpp` files (defaults to `.`)
    #[arg(long, value_hint = ValueHint::DirPath)]
    pub dir: Option<PathBuf>,

    /// Destination path for `compile_commands.json` (defaults to `<dir>/compile_commands.json`)
    #[arg(short = 'o', long = "out", value_hint = ValueHint::FilePath)]
    pub out: Option<PathBuf>,
}

impl CompdbArgs {
    /// Executes the `compdb` subcommand using the resolved configuration.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        CompDb::execute_compdb(self.dir.as_deref(), self.out.as_deref(), config)
    }
}

/// Converts mutually exclusive `--pch` and `--no-pch` CLI flags into an optional override.
fn resolve_pch_override(pch: bool, no_pch: bool) -> Option<bool> {
    if pch {
        Some(true)
    } else if no_pch {
        Some(false)
    } else {
        None
    }
}

/// Returns the host CPU parallelism count, falling back to `1` if unavailable.
fn default_worker_count() -> usize {
    std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1)
}

/// Returns Clap ANSI styling configuration for CLI help and diagnostics.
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
