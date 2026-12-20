// author: Walter Linhares
// created: 2026-06-23
// modified: 2026-12-19
use crate::utils::paths::PathUtilities;
use crate::utils::temp::TempFile;
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use colored::Colorize;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// formats C++ source files using `clang-format` with local or central rules.
pub struct Formatter;

impl Formatter {
    /// prints the formatter section header and formats `file` in place.
    pub fn execute_format(file: &Path) -> Result<()> {
        Ui::section("Code Formatter");
        Self::format(file)
    }

    /// formats `file` via `clang-format` and writes the result atomically.
    pub fn format(file: &Path) -> Result<()> {
        let (absolute_file, source) = Self::prepare(file)?;
        let file_name = absolute_file
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();

        let (work_dir, using_central) = Self::resolve_config(&absolute_file)?;

        let output = match Self::run_format(&work_dir, &file_name, &source) {
            Ok(output) => output,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Self::missing_warning();
                return Ok(());
            }
            Err(error) => return Err(error).context("Failed to run clang-format"),
        };

        if output.status.success() {
            Self::write_atomic(&absolute_file, &output.stdout)?;
            let config_kind = if using_central { "central" } else { "local" };
            Ui::ok(format!(
                "formatted {} (using {} config)",
                file.display(),
                config_kind
            ));
        } else {
            let error_message = Self::format_error(file, &output.stderr);
            return Err(anyhow::anyhow!(error_message));
        }

        Ok(())
    }

    /// canonicalizes `file`, verifies it is a regular file, and reads its bytes.
    fn prepare(file: &Path) -> Result<(PathBuf, Vec<u8>)> {
        let absolute_file = file
            .canonicalize()
            .context("File not found or invalid path")?;

        if !absolute_file.is_file() {
            anyhow::bail!("Invalid target: '{}' is a directory.", file.display());
        }

        let source = std::fs::read(&absolute_file).context("Failed to read source file")?;

        Ok((absolute_file, source))
    }

    /// resolves the `clang-format` working directory and whether central config is used.
    fn resolve_config(file: &Path) -> Result<(PathBuf, bool)> {
        if let Some(work_dir) = Self::find_config(file) {
            Ok((work_dir, false))
        } else {
            let central_dir = Self::central_config()?;
            Ok((central_dir, true))
        }
    }

    /// searches ancestor directories of `file` for `.clang-format` or `_clang-format`.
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

    /// ensures the central `.clang-format` exists and returns its parent directory.
    fn central_config() -> Result<PathBuf> {
        let project_dirs = match PathUtilities::project_dirs() {
            Some(dirs) => dirs,
            None => {
                let error_message =
                    String::from("Could not determine user configuration directory");
                return Err(anyhow::anyhow!(error_message));
            }
        };

        let config_dir = project_dirs.config_dir().to_path_buf();
        if !config_dir.exists() {
            PathUtilities::create_config(&config_dir)?;
        }

        let central_file = config_dir.join(".clang-format");
        if !central_file.exists() {
            let default_config = include_str!(".default.clang-format");
            Self::config_write(&central_file, default_config)?;
            Ui::info(format!(
                "Initialized optimised configuration at {}",
                central_file.display()
            ));
        }

        Ok(config_dir)
    }

    /// writes central formatter configuration and preserves any underlying filesystem error.
    fn config_write(path: &Path, content: &str) -> Result<()> {
        let error_message = format!(
            "Failed to write central .clang-format at {}",
            path.display()
        );
        std::fs::write(path, content).context(error_message)
    }

    /// spawns `clang-format` in `work_dir` and pipes `source` to its stdin.
    fn run_format(
        work_dir: &Path,
        file_name: &str,
        source: &[u8],
    ) -> std::io::Result<std::process::Output> {
        let mut command = Self::format_cmd(work_dir, file_name);
        Self::execute(&mut command, source)
    }

    /// constructs the `clang-format` command configured for stdin/stdout formatting.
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

    /// runs `command`, writes `stdin_data` to stdin, and collects its output.
    fn execute(command: &mut Command, stdin_data: &[u8]) -> std::io::Result<std::process::Output> {
        let mut child = command.spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(stdin_data)?;
        }
        child.wait_with_output()
    }

    /// writes `content` to a sibling temporary file and atomically renames it over `target`.
    pub fn write_atomic(target: &Path, content: &[u8]) -> Result<()> {
        TempFile::write_atomic(target, content)
    }

    /// emits installation instructions when `clang-format` is not found on `PATH`.
    fn missing_warning() {
        Ui::warn("clang-format is not installed or not in PATH.");
        Ui::info("Ubuntu/Debian: sudo apt install clang-format");
        Ui::info("Fedora: sudo dnf install clang-format");
        Ui::info("macOS: brew install clang-format");
    }

    /// formats `clang-format` stderr diagnostics into a user-facing error message.
    fn format_error(file: &Path, stderr: &[u8]) -> String {
        let mut error_message = format!("formatter failed on {}", file.display());
        let error_details = String::from_utf8_lossy(stderr);
        if !error_details.trim().is_empty() {
            for line in error_details.lines() {
                error_message.push_str(&format!("\n  {}  {}", "↳".dimmed(), line.trim().red()));
            }
        }
        error_message
    }
}

/// tests formatter input validation and error propagation.
#[cfg(test)]
mod tests {
    use super::Formatter;
    use crate::utils::temp::TempDir;
    use std::path::Path;

    /// failed source lookup retains its original operating-system error.
    #[test]
    fn missing_source() {
        let workspace =
            TempDir::create("formatter_missing").expect("temporary directory should exist");
        let source_path = workspace.path().join("missing.cpp");

        let error = Formatter::prepare(&source_path)
            .expect_err("missing source files should return an error");

        assert_eq!(
            error
                .downcast_ref::<std::io::Error>()
                .expect("the underlying io error should be preserved")
                .kind(),
            std::io::ErrorKind::NotFound
        );
    }

    /// directory inputs are rejected without attempting to format them.
    #[test]
    fn directory_source() {
        let workspace =
            TempDir::create("formatter_directory").expect("temporary directory should exist");

        let error = Formatter::prepare(Path::new(workspace.path()))
            .expect_err("directory inputs should return an error");

        assert!(error.to_string().contains("is a directory"));
    }

    /// central formatter configuration write failures retain their original I/O error.
    #[test]
    fn central_write() {
        let workspace =
            TempDir::create("formatter_config").expect("temporary directory should exist");

        let error = Formatter::config_write(workspace.path(), "configuration")
            .expect_err("writing configuration over a directory should fail");

        assert!(error.to_string().contains("central .clang-format"));
        assert!(error.downcast_ref::<std::io::Error>().is_some());
    }
}
