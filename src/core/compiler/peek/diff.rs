// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19

//! assembly diff operations using unified external output or an lcs fallback.

/// one line-level edit produced by the longest common subsequence alignment.
enum DiffOp<'a> {
    /// a line present identically in both inputs.
    Equal(&'a str),
    /// a line removed from the left input.
    Delete(&'a str),
    /// a line added in the right input.
    Insert(&'a str),
}

/// builds unified assembly diffs while keeping alignment state private.
pub(super) struct AssemblyDiff;

impl AssemblyDiff {
    /// computes a unified diff using system diff and falls back to the in-process algorithm.
    /// equal inputs return no output; temporary-file or process failures use the fallback.
    ///
    /// # parameters
    /// - `left`: original assembly text.
    /// - `right`: changed assembly text.
    /// - `left_label`: display label for the original text.
    /// - `right_label`: display label for the changed text.
    ///
    /// # returns
    /// unified diff text, or an empty string when the inputs match.
    pub(super) fn diff_asm(left: &str, right: &str, left_label: &str, right_label: &str) -> String {
        use crate::utils::temp::TempFile;
        use std::process::Command;

        if left == right {
            return String::new();
        }

        let left_file = match TempFile::create("peek_left", "s", left.as_bytes()) {
            Ok(file) => file,
            Err(_) => return Self::diff_fallback(left, right, left_label, right_label),
        };
        let right_file = match TempFile::create("peek_right", "s", right.as_bytes()) {
            Ok(file) => file,
            Err(_) => return Self::diff_fallback(left, right, left_label, right_label),
        };

        let output = Command::new("diff")
            .args(["-u", "--label", left_label, "--label", right_label])
            .arg(left_file.path())
            .arg(right_file.path())
            .output();

        match output {
            Ok(result) if matches!(result.status.code(), Some(0) | Some(1)) => {
                String::from_utf8_lossy(&result.stdout).into_owned()
            }
            _ => Self::diff_fallback(left, right, left_label, right_label),
        }
    }

    /// computes a unified diff using longest common subsequence line alignment.
    /// the inputs are read-only, and the output includes changed hunks and context.
    ///
    /// # parameters
    /// - `left`: original assembly text.
    /// - `right`: changed assembly text.
    /// - `left_label`: display label for the original text.
    /// - `right_label`: display label for the changed text.
    ///
    /// # returns
    /// unified diff text, or an empty string when the inputs match.
    pub(super) fn diff_fallback(
        left: &str,
        right: &str,
        left_label: &str,
        right_label: &str,
    ) -> String {
        if left == right {
            return String::new();
        }

        let left_lines: Vec<&str> = left.lines().collect();
        let right_lines: Vec<&str> = right.lines().collect();
        let operations = Self::diff_ops(&left_lines, &right_lines);
        Self::format_hunks(&operations, left_label, right_label)
    }

    /// builds an edit script after trimming shared prefixes and suffixes.
    /// the dynamic programming table stores longest common subsequence lengths.
    ///
    /// # parameters
    /// - `left_lines`: unmodified lines from the original assembly.
    /// - `right_lines`: changed lines from the comparison assembly.
    ///
    /// # returns
    /// ordered equal, deletion, and insertion operations that reconstruct both inputs.
    fn diff_ops<'a>(left_lines: &[&'a str], right_lines: &[&'a str]) -> Vec<DiffOp<'a>> {
        let mut prefix_len = 0;
        while prefix_len < left_lines.len()
            && prefix_len < right_lines.len()
            && left_lines[prefix_len] == right_lines[prefix_len]
        {
            prefix_len += 1;
        }

        let mut suffix_len = 0;
        while suffix_len < left_lines.len() - prefix_len
            && suffix_len < right_lines.len() - prefix_len
            && left_lines[left_lines.len() - 1 - suffix_len]
                == right_lines[right_lines.len() - 1 - suffix_len]
        {
            suffix_len += 1;
        }

        let middle_left = &left_lines[prefix_len..left_lines.len() - suffix_len];
        let middle_right = &right_lines[prefix_len..right_lines.len() - suffix_len];
        let left_len = middle_left.len();
        let right_len = middle_right.len();
        let columns = right_len + 1;
        let mut table = vec![0u32; (left_len + 1) * columns];

        for row in (0..left_len).rev() {
            for column in (0..right_len).rev() {
                if middle_left[row] == middle_right[column] {
                    table[row * columns + column] = table[(row + 1) * columns + (column + 1)] + 1;
                } else {
                    let down = table[(row + 1) * columns + column];
                    let across = table[row * columns + (column + 1)];
                    table[row * columns + column] = down.max(across);
                }
            }
        }

        let mut operations = Vec::with_capacity(left_lines.len() + right_lines.len());
        for line in &left_lines[..prefix_len] {
            operations.push(DiffOp::Equal(line));
        }

        let mut left_index = 0;
        let mut right_index = 0;
        while left_index < left_len && right_index < right_len {
            if middle_left[left_index] == middle_right[right_index] {
                operations.push(DiffOp::Equal(middle_left[left_index]));
                left_index += 1;
                right_index += 1;
            } else if table[(left_index + 1) * columns + right_index]
                >= table[left_index * columns + (right_index + 1)]
            {
                operations.push(DiffOp::Delete(middle_left[left_index]));
                left_index += 1;
            } else {
                operations.push(DiffOp::Insert(middle_right[right_index]));
                right_index += 1;
            }
        }
        while left_index < left_len {
            operations.push(DiffOp::Delete(middle_left[left_index]));
            left_index += 1;
        }
        while right_index < right_len {
            operations.push(DiffOp::Insert(middle_right[right_index]));
            right_index += 1;
        }

        for line in &left_lines[left_lines.len() - suffix_len..] {
            operations.push(DiffOp::Equal(line));
        }

        operations
    }

    /// groups edit operations into unified hunks with three lines of surrounding context.
    /// position counters track how each operation advances both input texts.
    ///
    /// # parameters
    /// - `operations`: ordered edit operations.
    /// - `left_label`: display label for the original text.
    /// - `right_label`: display label for the changed text.
    ///
    /// # returns
    /// formatted unified diff text, or an empty string when no edit exists.
    fn format_hunks(operations: &[DiffOp<'_>], left_label: &str, right_label: &str) -> String {
        const CONTEXT: usize = 3;

        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for (index, operation) in operations.iter().enumerate() {
            if matches!(operation, DiffOp::Equal(_)) {
                continue;
            }
            let window_start = index.saturating_sub(CONTEXT);
            let window_end = (index + CONTEXT + 1).min(operations.len());
            match ranges.last_mut() {
                Some(last) if last.1 >= window_start => {
                    last.1 = window_end;
                    continue;
                }
                _ => {}
            }
            ranges.push((window_start, window_end));
        }

        if ranges.is_empty() {
            return String::new();
        }

        let mut left_at = Vec::with_capacity(operations.len() + 1);
        let mut right_at = Vec::with_capacity(operations.len() + 1);
        let mut left_pos = 0usize;
        let mut right_pos = 0usize;
        left_at.push(left_pos);
        right_at.push(right_pos);
        for operation in operations {
            match operation {
                DiffOp::Equal(_) => {
                    left_pos += 1;
                    right_pos += 1;
                }
                DiffOp::Delete(_) => left_pos += 1,
                DiffOp::Insert(_) => right_pos += 1,
            }
            left_at.push(left_pos);
            right_at.push(right_pos);
        }

        let mut output = String::new();
        output.push_str(&format!("--- {left_label}\n+++ {right_label}\n"));

        for (hunk_start, hunk_end) in ranges {
            let left_count = left_at[hunk_end] - left_at[hunk_start];
            let right_count = right_at[hunk_end] - right_at[hunk_start];
            let left_start = if left_count == 0 {
                left_at[hunk_start]
            } else {
                left_at[hunk_start] + 1
            };
            let right_start = if right_count == 0 {
                right_at[hunk_start]
            } else {
                right_at[hunk_start] + 1
            };
            output.push_str(&format!(
                "@@ -{left_start},{left_count} +{right_start},{right_count} @@\n"
            ));

            for operation in &operations[hunk_start..hunk_end] {
                match operation {
                    DiffOp::Equal(line) => {
                        output.push(' ');
                        output.push_str(line);
                        output.push('\n');
                    }
                    DiffOp::Delete(line) => {
                        output.push('-');
                        output.push_str(line);
                        output.push('\n');
                    }
                    DiffOp::Insert(line) => {
                        output.push('+');
                        output.push_str(line);
                        output.push('\n');
                    }
                }
            }
        }

        output
    }
}
