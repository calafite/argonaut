use crate::core::compiler::Compiler;
use crate::utils::paths::ProjectLayout;
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use colored::Colorize;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// Maximum number of characters displayed in single-line case previews.
const PREVIEW_MAX_CHARS: usize = 64;

/// Metadata and filesystem paths describing a single saved test case pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseEntry {
    /// Identifier of the test case (for example, `"1"` or `"sample"`).
    pub id: String,
    /// Path to the input fixture file (`in_<id>.txt`).
    pub input_path: PathBuf,
    /// Path to the paired expected output file (`out_<id>.txt`), if present.
    pub output_path: Option<PathBuf>,
    /// Size of `input_path` in bytes.
    pub input_bytes: u64,
    /// Size of `output_path` in bytes, when present.
    pub output_bytes: Option<u64>,
}

/// Manages creation, listing, and deletion of saved test cases under `.argo/tests/<stem>/`.
pub struct CaseManager;

impl CaseManager {
    /// Adds a new numbered test case in `tests_dir`, returning the assigned numeric ID.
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

    /// Lists all `in_<id>.txt` cases in `tests_dir` sorted numerically, paired with `out_<id>.txt`.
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

    /// Removes `in_<id>.txt` and `out_<id>.txt` from `tests_dir`, failing if neither exists.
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

    /// Resolves `target` and adds a new test case from file paths or standard input.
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

    /// Resolves `target` and prints all saved test cases with byte sizes and previews.
    pub fn execute_ls(target: Option<&str>) -> Result<()> {
        let (tests_dir, display) = Self::tests_dir(target)?;
        let cases = Self::list_cases(&tests_dir)?;

        Ui::section("Test Cases");
        Ui::meta("target", display);
        Ui::meta("dir", tests_dir.display());

        if cases.is_empty() {
            Ui::info("No test cases found.");
            return Ok(());
        }

        println!();
        for entry in cases {
            let out_size = match entry.output_bytes {
                Some(bytes) => format!("{bytes} B"),
                None => "missing".to_string(),
            };
            Ui::meta(
                format!("case {}", entry.id),
                format!("in: {} B, out: {}", entry.input_bytes, out_size),
            );

            let in_preview = Self::preview_file(&entry.input_path);
            let out_preview = match entry.output_path {
                Some(ref path) => Self::preview_file(path),
                None => "(missing)".dimmed().to_string(),
            };
            println!("      {} {}", "in :".dimmed(), in_preview);
            println!("      {} {}", "out:".dimmed(), out_preview);
        }

        Ok(())
    }

    /// Resolves `target` and removes the test case identified by `id`.
    pub fn execute_rm(target: Option<&str>, id: &str) -> Result<()> {
        let (tests_dir, display) = Self::tests_dir(target)?;
        Self::remove_case(&tests_dir, id)?;

        Ui::section("Test Cases");
        Ui::meta("target", display);
        Ui::ok(format!("removed test case {id}"));
        Ok(())
    }

    /// Resolves `target` to its binary and returns the associated `.argo/tests/<stem>` path and display label.
    fn tests_dir(target: Option<&str>) -> Result<(PathBuf, String)> {
        let (binary, display) = Compiler::resolve_target(target)?;
        let stem = binary.file_stem().unwrap_or_default().to_string_lossy();
        let layout = ProjectLayout::from_binary(&binary);
        Ok((layout.tests_dir(&stem), display))
    }

    /// Computes the highest existing numeric case ID among `in_<id>.txt` and `out_<id>.txt` files.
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

    /// Extracts `<id>` from `<prefix><id>.txt` when non-empty.
    fn parse_id<'a>(file_name: &'a str, prefix: &str) -> Option<&'a str> {
        let stripped = file_name.strip_prefix(prefix)?.strip_suffix(".txt")?;
        if stripped.is_empty() {
            None
        } else {
            Some(stripped)
        }
    }

    /// Produces a sort key placing numeric case IDs in ascending numerical order before non-numeric IDs.
    fn sort_key(id: &str) -> (bool, u32, String) {
        match id.parse::<u32>() {
            Ok(numeric) => (false, numeric, String::new()),
            Err(_) => (true, u32::MAX, id.to_string()),
        }
    }

    /// Reads `path` and formats a single-line truncated preview for terminal display.
    fn preview_file(path: &Path) -> String {
        let content = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(_) => return "(unreadable)".dimmed().to_string(),
        };
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return "(empty)".dimmed().to_string();
        }
        let mut flat = trimmed.replace('\r', "").replace('\n', " ↵ ");
        if flat.chars().count() > PREVIEW_MAX_CHARS {
            let cutoff = flat
                .char_indices()
                .map(|(idx, _)| idx)
                .nth(PREVIEW_MAX_CHARS)
                .unwrap_or(flat.len());
            flat.truncate(cutoff);
            flat.push_str("...");
        }
        flat
    }
}
