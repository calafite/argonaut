// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19

//! rendering helpers for test-case listings.

use super::CaseEntry;
use crate::utils::ui::Ui;
use colored::Colorize;
use std::fs;
use std::path::Path;

/// renders test-case listings and bounded previews for their input and output files.
pub(super) struct CaseDisplay;

impl CaseDisplay {
    /// prints the list heading, case sizes, and safe previews for each case.
    /// unreadable preview files are displayed as placeholders without aborting the listing.
    ///
    /// # parameters
    /// - `tests_dir`: directory represented by the listing.
    /// - `display`: target label shown in the heading.
    /// - `cases`: sorted cases with their file metadata.
    pub(super) fn list_cases(tests_dir: &Path, display: &str, cases: &[CaseEntry]) {
        Ui::section("Test Cases");
        Ui::meta("target", display);
        Ui::meta("dir", tests_dir.display());

        if cases.is_empty() {
            Ui::info("No test cases found.");
            return;
        }

        println!();
        for entry in cases {
            let output_size = match entry.output_bytes {
                Some(bytes) => format!("{bytes} B"),
                None => "missing".to_string(),
            };
            Ui::meta(
                format!("case {}", entry.id),
                format!("in: {} B, out: {}", entry.input_bytes, output_size),
            );

            let input_preview = Self::preview_file(&entry.input_path);
            let output_preview = match entry.output_path.as_deref() {
                Some(path) => Self::preview_file(path),
                None => "(missing)".dimmed().to_string(),
            };
            println!("      {} {}", "in :".dimmed(), input_preview);
            println!("      {} {}", "out:".dimmed(), output_preview);
        }
    }

    /// reads and flattens a preview while limiting its length to 64 characters.
    /// unreadable and empty files receive distinct placeholders.
    ///
    /// # parameters
    /// - `path`: file to read for the preview.
    ///
    /// # returns
    /// a bounded display string or a placeholder when content is unavailable.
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
        const PREVIEW_MAX_CHARS: usize = 64;
        if flat.chars().count() > PREVIEW_MAX_CHARS {
            let cutoff = flat
                .char_indices()
                .map(|(index, _)| index)
                .nth(PREVIEW_MAX_CHARS)
                .unwrap_or(flat.len());
            flat.truncate(cutoff);
            flat.push_str("...");
        }
        flat
    }
}
