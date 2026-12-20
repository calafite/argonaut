// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19
//! argument types for test execution, case management, stress runs, and interaction.
use crate::config::settings::Configuration;
use crate::core::cases::CaseManager;
use crate::core::interact::{InteractConfig, Interactor};
use crate::core::stress::{StressConfig, StressTester};
use crate::core::tester::{TestOptions, Tester};
use anyhow::Result;
use clap::{Args, Subcommand, ValueHint};
use std::path::PathBuf;

/// arguments for the `argo test` subcommand.
#[derive(Args)]
pub struct TestArgs {
    /// binary or problem whose saved cases should run.
    #[arg(value_hint = ValueHint::FilePath, help = "Target binary or problem name (e.g. 'A', '1900B', 'solution.cpp'). If omitted, the most recently compiled binary is automatically selected")]
    pub target: Option<String>,

    /// reads interactive input before running test cases.
    #[arg(
        long,
        conflicts_with = "no_input",
        help = "Force feeding input from input.txt without prompting"
    )]
    pub input: bool,

    /// disables automatic input handling.
    #[arg(
        long,
        help = "Force interactive manual terminal input, skipping input.txt"
    )]
    pub no_input: bool,

    /// tolerance used for floating-point output comparisons.
    #[arg(
        long,
        help = "Absolute/relative tolerance for floating-point output comparison"
    )]
    pub eps: Option<f64>,

    /// compares output without regard to letter case.
    #[arg(
        long,
        help = "Ignore ASCII case differences when comparing output tokens"
    )]
    pub ignore_case: bool,

    /// path to a custom output checker.
    #[arg(long, value_hint = ValueHint::FilePath, help = "Custom checker (`.cpp` source or compiled executable) receiving `<in> <actual> <expected>`")]
    pub checker: Option<PathBuf>,

    /// runs only the saved case with this identifier.
    #[arg(long, help = "Run only the test case matching this ID")]
    pub case: Option<String>,

    /// rebuilds the solution before running tests.
    #[arg(
        short = 'r',
        long,
        help = "Rebuild stale binaries automatically before running tests"
    )]
    pub rebuild: bool,
}

impl TestArgs {
    /// executes the `test` subcommand using `config` and parsed test options.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        let options = TestOptions {
            eps: self.eps,
            ignore_case: self.ignore_case,
            checker: self.checker,
            case_filter: self.case,
            rebuild: self.rebuild,
        };
        Tester::test_with(
            self.target.as_deref(),
            self.input,
            self.no_input,
            options,
            config,
        )
    }
}

/// arguments for the `argo case` subcommand.
#[derive(Args)]
pub struct CaseArgs {
    /// test case management action to execute.
    #[command(subcommand)]
    pub command: CaseSubcommand,
}

impl CaseArgs {
    /// executes the selected `case` subcommand.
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

/// subcommands under `argo case` for managing saved test fixtures.
#[derive(Subcommand)]
pub enum CaseSubcommand {
    #[command(about = "Add a new numbered test case from files or stdin")]
    /// adds a saved test case from input and expected output.
    Add {
        /// binary or problem that owns the new test case.
        #[arg(value_hint = ValueHint::FilePath, help = "Target binary or problem name (defaults to newest compiled binary)")]
        target: Option<String>,

        /// file containing the test input.
        #[arg(short = 'i', long = "input", value_hint = ValueHint::FilePath, help = "Path to an input fixture file (reads from stdin when omitted)")]
        input: Option<PathBuf>,

        /// file containing the expected test output.
        #[arg(short = 'o', long = "output", value_hint = ValueHint::FilePath, help = "Path to an expected output file (writes empty output when omitted)")]
        output: Option<PathBuf>,
    },
    #[command(about = "List saved test cases with sizes and output previews")]
    /// lists saved test cases for a binary or problem.
    Ls {
        /// binary or problem whose test cases are listed.
        #[arg(value_hint = ValueHint::FilePath, help = "Target binary or problem name (defaults to newest compiled binary)")]
        target: Option<String>,
    },
    #[command(about = "Remove a saved test case by ID")]
    /// removes a saved test case.
    Rm {
        /// identifier of the test case to remove.
        #[arg(help = "Test case ID to remove (e.g. '1', '2')")]
        id: String,

        /// binary or problem that owns the test case.
        #[arg(value_hint = ValueHint::FilePath, help = "Target binary or problem name (defaults to newest compiled binary)")]
        target: Option<String>,
    },
}

/// arguments for the `argo stress` subcommand.
#[derive(Args)]
pub struct StressArgs {
    /// candidate solution checked against the reference.
    #[arg(value_hint = ValueHint::FilePath, help = "Candidate solution source file or compiled executable")]
    pub solution: PathBuf,

    /// reference solution used to verify candidate results.
    #[arg(value_hint = ValueHint::FilePath, help = "Brute-force reference source file or compiled executable")]
    pub brute: PathBuf,

    /// program that creates each test input.
    #[arg(value_hint = ValueHint::FilePath, help = "Test generator source file or compiled executable accepting a 1-based seed argument")]
    pub generator: PathBuf,

    /// number of generated cases to execute.
    #[arg(
        long,
        default_value_t = 100,
        help = "Number of generated stress cases to execute"
    )]
    pub cases: usize,

    /// number of worker threads used for testing.
    #[arg(
        short = 'j',
        long,
        help = "Number of concurrent worker threads (defaults to host CPU parallelism)"
    )]
    pub jobs: Option<usize>,

    /// per-case time limit for the candidate solution.
    #[arg(
        long,
        help = "Per-case wall-clock time limit in milliseconds for the candidate solution"
    )]
    pub time_limit: Option<u64>,

    /// memory limit applied to the candidate solution.
    #[arg(
        long,
        help = "Memory limit in megabytes enforced on the candidate solution"
    )]
    pub memory_limit: Option<usize>,

    /// tolerance used for floating-point output comparisons.
    #[arg(
        long,
        help = "Absolute/relative tolerance for floating-point output comparison"
    )]
    pub eps: Option<f64>,

    /// compares output without regard to letter case.
    #[arg(
        long,
        help = "Ignore ASCII case differences when comparing output tokens"
    )]
    pub ignore_case: bool,

    /// path to a custom output checker.
    #[arg(long, value_hint = ValueHint::FilePath, help = "Custom checker (`.cpp` source or compiled executable) receiving `<in> <actual> <expected>`")]
    pub checker: Option<PathBuf>,

    /// prevents failing cases from being saved.
    #[arg(
        long,
        help = "Do not save a failing counterexample into `.argo/tests/<solution>/`"
    )]
    pub no_save: bool,
}

impl StressArgs {
    /// executes the `stress` subcommand using `config` and parsed stress options.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        let jobs = self.jobs.unwrap_or_else(worker_count);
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

/// arguments for the `argo interact` subcommand.
#[derive(Args)]
pub struct InteractArgs {
    /// candidate solution connected to the interactor.
    #[arg(value_hint = ValueHint::FilePath, help = "Candidate solution source file or compiled executable")]
    pub solution: PathBuf,

    /// judge program that exchanges data with the solution.
    #[arg(value_hint = ValueHint::FilePath, help = "Interactor judge source file or compiled executable")]
    pub interactor: PathBuf,

    /// maximum runtime allowed for the interaction.
    #[arg(
        long,
        default_value_t = 5000,
        help = "Wall-clock timeout in milliseconds before terminating both processes"
    )]
    pub time_limit: u64,

    /// memory limit applied to the candidate solution.
    #[arg(
        long,
        help = "Memory limit in megabytes enforced on the candidate solution"
    )]
    pub memory_limit: Option<usize>,

    /// suppresses per-step interaction output.
    #[arg(
        short = 'q',
        long,
        help = "Suppress live `>` / `<` transcript output during interaction"
    )]
    pub quiet: bool,

    /// arguments forwarded to the candidate solution.
    #[arg(
        long = "args",
        allow_hyphen_values = true,
        help = "Argument forwarded to the interactor executable (repeatable)"
    )]
    pub args: Vec<String>,
}

impl InteractArgs {
    /// executes the `interact` subcommand using `config` and parsed interaction options.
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

/// returns the available worker count, falling back to one if unavailable.
fn worker_count() -> usize {
    std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1)
}
