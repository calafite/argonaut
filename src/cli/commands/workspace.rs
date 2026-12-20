// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19
//! argument types for workspace setup, parser serving, cleanup, and configuration commands.
use crate::config::settings::{ConfigManager, Configuration};
use crate::core::clean::Cleaner;
use crate::core::scaffold::Scaffold;
use crate::parser::server::{ListenOptions, ProblemListener};
use anyhow::Result;
use clap::Args;

/// arguments for the `argo new` subcommand.
#[derive(Args)]
pub struct NewArgs {
    /// problem code or workspace name.
    #[arg(help = "Problem code or file name (e.g. 'A', '1899A', 'dp_knapsack')")]
    pub name: String,

    /// replaces files that already exist.
    #[arg(
        short,
        long,
        help = "Overwrite an existing `<name>.cpp` file if it already exists"
    )]
    pub force: bool,
}

impl NewArgs {
    /// executes the `new` subcommand using the resolved configuration.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        Scaffold::execute_new(&self.name, self.force, config)
    }
}

/// arguments for the `argo listen` subcommand.
#[derive(Args)]
pub struct ListenArgs {
    /// local TCP port used by the parser listener.
    #[arg(
        short,
        long,
        default_value_t = 10045,
        help = "Port to listen on for incoming Competitive Companion HTTP requests"
    )]
    pub port: u16,

    /// derives compact problem names from supported URLs.
    #[arg(
        short,
        long,
        help = "Extract short problem codes from URLs (e.g. '1900A') rather than full problem names"
    )]
    pub short: bool,

    /// places related batch problems under a shared directory.
    #[arg(
        long,
        help = "Nest batched contest problems inside a sanitized contest group subdirectory"
    )]
    pub group_batch: bool,

    /// stops the listener after the active batch completes.
    #[arg(
        long,
        help = "Stop the listener automatically after receiving the final problem in a batch"
    )]
    pub exit_after_batch: bool,
}

impl ListenArgs {
    /// executes the `listen` subcommand using the resolved configuration.
    pub fn execute(self, config: &Configuration) -> Result<()> {
        let options = ListenOptions {
            port: self.port,
            short_override: self.short,
            group_batch: self.group_batch,
            exit_after_batch: self.exit_after_batch,
        };
        ProblemListener::listen_with(options, config)
    }
}

/// arguments for the `argo clean` subcommand.
#[derive(Args)]
pub struct CleanArgs {
    /// removes the entire cache, including saved tests and profiles.
    #[arg(
        long,
        help = "Delete entire `.argo` directories, including saved tests and profile baselines"
    )]
    pub all: bool,

    /// searches nested workspaces for caches.
    #[arg(
        short = 'r',
        long,
        help = "Recursively discover `.argo` caches in nested subdirectories"
    )]
    pub recursive: bool,

    /// reports cleanup actions without deleting files.
    #[arg(
        long,
        help = "Preview removable caches and byte counts without deleting files"
    )]
    pub dry_run: bool,
}

impl CleanArgs {
    /// executes the `clean` subcommand.
    pub fn execute(self) -> Result<()> {
        Cleaner::execute_clean(self.all, self.recursive, self.dry_run)
    }
}

/// arguments for the `argo config` subcommand.
#[derive(Args)]
pub struct ConfigArgs {
    /// creates the default configuration file.
    #[arg(
        long,
        help = "Create a default `Config.toml` at the platform configuration path"
    )]
    pub init: bool,

    /// prints the resolved configuration file path.
    #[arg(long, help = "Print the resolved `Config.toml` filesystem path")]
    pub path: bool,

    /// prints the active configuration values.
    #[arg(long, help = "Display the active configuration serialized as TOML")]
    pub show: bool,

    /// replaces an existing configuration file.
    #[arg(
        short = 'f',
        long,
        help = "Overwrite an existing `Config.toml` when used with `--init`"
    )]
    pub force: bool,
}

impl ConfigArgs {
    /// executes the `config` subcommand.
    pub fn execute(self) -> Result<()> {
        ConfigManager::execute_config(self.init, self.path, self.show, self.force)
    }
}
