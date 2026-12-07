use clap::Parser;

use argonaut::cli::app::Cli;
use argonaut::utils::ui::Ui;

/// Parses CLI arguments, executes the selected command, and exits non-zero on failure.
fn main() {
    if let Err(err) = Cli::parse().execute() {
        Ui::fail(err.to_string());
        std::process::exit(1);
    }
}
