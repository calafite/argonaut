// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19

mod display;

use crate::core::compiler::Compiler;
use crate::utils::paths::ProjectLayout;
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// metadata for a saved case and its paired input and output files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseEntry {
    /// identifier of the test case (for example, `"1"` or `"sample"`).
    pub id: String,
    /// path to the input fixture file (`in_<id>.txt`).
    pub input_path: PathBuf,
    /// path to the paired expected output file (`out_<id>.txt`), if present.
    pub output_path: Option<PathBuf>,
    /// size of `input_path` in bytes.
    pub input_bytes: u64,
    /// size of `output_path` in bytes, when present.
    pub output_bytes: Option<u64>,
}

/// manages case files and resolves command-facing operations.
pub struct CaseManager;

impl CaseManager {
    /// allocates the next numeric identifier and writes an input and output pair.
    /// directory, write, and identifier-overflow failures are returned with path context.
    pub fn add_case(tests_dir: &Path, input: &str, output: &str) -> Result<u32> {
        let dir_err = || format!("Failed to create test directory: {}", tests_dir.display());
        fs::create_dir_all(tests_dir).with_context(dir_err)?;

        let highest_id = Self::max_id(tests_dir)?;
        let next_id = highest_id
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("Test case ID overflow in {}", tests_dir.display()))?;

        let in_path = tests_dir.join(format!("in_{next_id}.txt"));
        let out_path = tests_dir.join(format!("out_{next_id}.txt"));

        let in_err = || format!("Failed to write test input: {}", in_path.display());
        fs::write(&in_path, input).with_context(in_err)?;

        let out_err = || format!("Failed to write test output: {}", out_path.display());
        fs::write(&out_path, output).with_context(out_err)?;

        Ok(next_id)
    }

    /// reads input files, attaches any matching output metadata, and sorts by numeric identifier.
    /// a missing directory yields an empty list; invalid paths and read failures return errors.
    pub fn list_cases(tests_dir: &Path) -> Result<Vec<CaseEntry>> {
        if !tests_dir.exists() {
            return Ok(Vec::new());
        }
        if !tests_dir.is_dir() {
            anyhow::bail!(
                "Test directory path is not a directory: {}",
                tests_dir.display()
            );
        }

        let read_err = || format!("Failed to read test directory: {}", tests_dir.display());
        let entries = fs::read_dir(tests_dir).with_context(read_err)?;

        let mut cases = Vec::new();
        for entry in entries {
            let entry_err = || {
                format!(
                    "Failed to inspect entry in test directory: {}",
                    tests_dir.display()
                )
            };
            let entry = entry.with_context(entry_err)?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }

            let file_name = entry.file_name();
            let name = file_name.to_string_lossy();
            let id = match Self::parse_id(&name, "in_") {
                Some(id) => id,
                None => continue,
            };

            let stat_err = || format!("Failed to stat input file: {}", path.display());
            let input_bytes = fs::metadata(&path).with_context(stat_err)?.len();

            let out_file = tests_dir.join(format!("out_{id}.txt"));
            let (output_path, output_bytes) = if out_file.is_file() {
                let out_stat = || format!("Failed to stat output file: {}", out_file.display());
                let bytes = fs::metadata(&out_file).with_context(out_stat)?.len();
                (Some(out_file), Some(bytes))
            } else {
                (None, None)
            };

            cases.push(CaseEntry {
                id: id.to_string(),
                input_path: path,
                output_path,
                input_bytes,
                output_bytes,
            });
        }

        cases.sort_by_key(|entry| Self::sort_key(&entry.id));
        Ok(cases)
    }

    /// removes the input and output files for one identifier.
    /// rejects path separators and reports an error when neither file exists.
    pub fn remove_case(tests_dir: &Path, id: &str) -> Result<()> {
        if id.is_empty() || id.contains('/') || id.contains('\\') {
            anyhow::bail!("Invalid test case ID '{}'", id);
        }

        let in_path = tests_dir.join(format!("in_{id}.txt"));
        let out_path = tests_dir.join(format!("out_{id}.txt"));
        let mut removed_any = false;

        if in_path.exists() {
            let in_err = || format!("Failed to remove input file: {}", in_path.display());
            fs::remove_file(&in_path).with_context(in_err)?;
            removed_any = true;
        }
        if out_path.exists() {
            let out_err = || format!("Failed to remove output file: {}", out_path.display());
            fs::remove_file(&out_path).with_context(out_err)?;
            removed_any = true;
        }

        if !removed_any {
            anyhow::bail!("Test case '{}' not found in {}", id, tests_dir.display());
        }

        Ok(())
    }

    /// reads optional input and output files and creates a new case.
    /// omitted input is collected from standard input; file and input errors propagate.
    pub fn execute_add(
        target: Option<&str>,
        input_file: Option<&Path>,
        output_file: Option<&Path>,
    ) -> Result<()> {
        let (tests_dir, display) = Self::tests_dir(target)?;

        let input = match input_file {
            Some(path) => {
                let in_err = || format!("Failed to read input file: {}", path.display());
                fs::read_to_string(path).with_context(in_err)?
            }
            None => {
                Ui::info("Reading test input from stdin (Ctrl+D when done)...");
                let mut buffer = String::new();
                io::stdin()
                    .read_to_string(&mut buffer)
                    .context("Failed to read test input from stdin")?;
                buffer
            }
        };

        let output = match output_file {
            Some(path) => {
                let out_err = || format!("Failed to read output file: {}", path.display());
                fs::read_to_string(path).with_context(out_err)?
            }
            None => String::new(),
        };

        let id = Self::add_case(&tests_dir, &input, &output)?;
        Ui::section("Test Cases");
        Ui::meta("target", display);
        Ui::ok(format!("added test case {id} in {}", tests_dir.display()));
        Ok(())
    }

    /// resolves a target and displays its test cases.
    pub fn execute_ls(target: Option<&str>) -> Result<()> {
        let (tests_dir, display) = Self::tests_dir(target)?;
        let cases = Self::list_cases(&tests_dir)?;
        display::CaseDisplay::list_cases(&tests_dir, &display, &cases);
        Ok(())
    }

    /// resolves a target and removes one case pair.
    pub fn execute_rm(target: Option<&str>, id: &str) -> Result<()> {
        let (tests_dir, display) = Self::tests_dir(target)?;
        Self::remove_case(&tests_dir, id)?;

        Ui::section("Test Cases");
        Ui::meta("target", display);
        Ui::ok(format!("removed test case {id}"));
        Ok(())
    }

    /// resolves a compiled target and returns its test directory and display label.
    fn tests_dir(target: Option<&str>) -> Result<(PathBuf, String)> {
        let (binary, display) = Compiler::resolve_target(target)?;
        let stem = binary.file_stem().unwrap_or_default().to_string_lossy();
        let layout = ProjectLayout::from_binary(&binary);
        Ok((layout.tests_dir(&stem), display))
    }

    /// scans both input and output names and returns the largest valid numeric identifier.
    fn max_id(tests_dir: &Path) -> Result<u32> {
        let read_err = || format!("Failed to read test directory: {}", tests_dir.display());
        let entries = fs::read_dir(tests_dir).with_context(read_err)?;
        let mut highest_id = 0u32;

        for entry in entries {
            let entry_err = || {
                format!(
                    "Failed to inspect entry in test directory: {}",
                    tests_dir.display()
                )
            };
            let entry = entry.with_context(entry_err)?;
            if !entry.path().is_file() {
                continue;
            }
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy();
            let candidate = Self::parse_id(&name, "in_").or_else(|| Self::parse_id(&name, "out_"));
            let numeric_id = match candidate.and_then(|id| id.parse::<u32>().ok()) {
                Some(parsed) => parsed,
                None => continue,
            };
            if numeric_id > highest_id {
                highest_id = numeric_id;
            }
        }

        Ok(highest_id)
    }

    /// returns the nonempty identifier between the required prefix and `.txt` suffix.
    fn parse_id<'a>(file_name: &'a str, prefix: &str) -> Option<&'a str> {
        let stripped = file_name.strip_prefix(prefix)?.strip_suffix(".txt")?;
        if stripped.is_empty() {
            None
        } else {
            Some(stripped)
        }
    }

    /// orders numeric identifiers first and nonnumeric identifiers lexically afterward.
    fn sort_key(id: &str) -> (bool, u32, String) {
        match id.parse::<u32>() {
            Ok(numeric) => (false, numeric, String::new()),
            Err(_) => (true, u32::MAX, id.to_string()),
        }
    }
}
