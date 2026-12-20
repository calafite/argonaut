// author: Walter Linhares
// created: 2026-06-05
// modified: 2026-12-19
use clap::Parser;

use argonaut::cli::app::Cli;
use argonaut::utils::ui::Ui;

/// parses arguments, executes the selected command, and exits on failure.
fn main() {
    let result = Cli::parse().execute();
    if let Err(error) = result {
        Ui::fail(error.to_string());
        std::process::exit(1);
    }
}
