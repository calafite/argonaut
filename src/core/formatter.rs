use crate::utils::paths::PathUtilities;
use crate::utils::temp::TempFile;
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use colored::Colorize;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Formats C++ source files using `clang-format` with local or central rules.
pub struct Formatter;

impl Formatter {
    /// Prints the formatter section header and formats `file` in place.
    pub fn execute_format(file: &Path) -> Result<()> {
        Ui::section("Code Formatter");
        Self::format(file)
    }

    /// Formats `file` via `clang-format` and writes the result atomically.
    pub fn format(file: &Path) -> Result<()> {
        let (abs_file, source) = Self::prepare(file)?;
        let file_name = abs_file.file_name().unwrap_or_default().to_string_lossy();

        let (work_dir, using_central) = Self::resolve_config(&abs_file)?;

        let output = match Self::run_format(&work_dir, &file_name, &source) {
            Ok(output) => output,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Self::missing_warning();
                return Ok(());
            }
            Err(error) => return Err(error).context("Failed to run clang-format"),
        };

        if output.status.success() {
            Self::write_atomic(&abs_file, &output.stdout)?;
            let config_kind = if using_central { "central" } else { "local" };
            Ui::ok(format!(
                "formatted {} (using {} config)",
                file.display(),
                config_kind
            ));
        } else {
            let err_str = Self::format_err(file, &output.stderr);
            return Err(anyhow::anyhow!(err_str));
        }

        Ok(())
    }

    /// Canonicalizes `file`, verifies it is a regular file, and reads its bytes.
    fn prepare(file: &Path) -> Result<(PathBuf, Vec<u8>)> {
        let abs_file = match file.canonicalize() {
            Ok(file) => file,
            Err(_) => {
                let err_msg = String::from("File not found or invalid path");
                return Err(anyhow::anyhow!(err_msg));
            }
        };

        if !abs_file.is_file() {
            anyhow::bail!("Invalid target: '{}' is a directory.", file.display());
        }

        let source = match std::fs::read(&abs_file) {
            Ok(content) => content,
            Err(_) => {
                let err_msg = String::from("Failed to read source file");
                return Err(anyhow::anyhow!(err_msg));
            }
        };

        Ok((abs_file, source))
    }

    /// Resolves the `clang-format` working directory and whether central config is used.
    fn resolve_config(file: &Path) -> Result<(PathBuf, bool)> {
        if let Some(work_dir) = Self::find_config(file) {
            Ok((work_dir, false))
        } else {
            let central_dir = Self::central_config()?;
            Ok((central_dir, true))
        }
    }

    /// Searches ancestor directories of `file` for `.clang-format` or `_clang-format`.
    fn find_config(file: &Path) -> Option<PathBuf> {
        let mut current = Some(PathUtilities::parent_dir(file));
        while let Some(dir) = current {
            let exists = dir.join(".clang-format").exists() || dir.join("_clang-format").exists();

            if exists {
                return Some(dir.to_path_buf());
            }
            current = dir.parent();
        }
        None
    }

    /// Ensures the central `.clang-format` exists and returns its parent directory.
    fn central_config() -> Result<PathBuf> {
        let project_dirs = match PathUtilities::project_dirs() {
            Some(dirs) => dirs,
            None => {
                let err_msg = String::from("Could not determine user configuration directory");
                return Err(anyhow::anyhow!(err_msg));
            }
        };

        let config_dir = project_dirs.config_dir().to_path_buf();
        if !config_dir.exists() {
            PathUtilities::create_config(&config_dir)?;
        }

        let central_file = config_dir.join(".clang-format");
        if !central_file.exists() {
            let default_cfg = include_str!(".default.clang-format");
            let result = std::fs::write(&central_file, default_cfg);
            if result.is_err() {
                anyhow::bail!("Failed to write central .clang-format");
            }
            Ui::info(format!(
                "Initialized optimised configuration at {}",
                central_file.display()
            ));
        }

        Ok(config_dir)
    }

    /// Spawns `clang-format` in `work_dir` and pipes `source` to its stdin.
    fn run_format(
        work_dir: &Path,
        file_name: &str,
        source: &[u8],
    ) -> std::io::Result<std::process::Output> {
        let mut command = Self::format_cmd(work_dir, file_name);
        Self::execute(&mut command, source)
    }

    /// Constructs the `clang-format` command configured for stdin/stdout formatting.
    fn format_cmd(work_dir: &Path, file_name: &str) -> Command {
        let mut command = Command::new("clang-format");
        command
            .current_dir(work_dir)
            .arg("--style=file")
            .arg(format!("--assume-filename={}", file_name))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// Runs `command`, writes `stdin_data` to stdin, and collects its output.
    fn execute(command: &mut Command, stdin_data: &[u8]) -> std::io::Result<std::process::Output> {
        let mut child = command.spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(stdin_data)?;
        }
        child.wait_with_output()
    }

    /// Writes `content` to a sibling temporary file and atomically renames it over `target`.
    pub fn write_atomic(target: &Path, content: &[u8]) -> Result<()> {
        TempFile::write_atomic(target, content)
    }

    /// Emits installation instructions when `clang-format` is not found on `PATH`.
    fn missing_warning() {
        Ui::warn("clang-format is not installed or not in PATH.");
        Ui::info("Ubuntu/Debian: sudo apt install clang-format");
        Ui::info("Fedora: sudo dnf install clang-format");
        Ui::info("macOS: brew install clang-format");
    }

    /// Formats `clang-format` stderr diagnostics into a user-facing error message.
    fn format_err(file: &Path, stderr: &[u8]) -> String {
        let mut err_str = format!("formatter failed on {}", file.display());
        let err_msg = String::from_utf8_lossy(stderr);
        if !err_msg.trim().is_empty() {
            for line in err_msg.lines() {
                err_str.push_str(&format!("\n  {}  {}", "↳".dimmed(), line.trim().red()));
            }
        }
        err_str
    }
}
