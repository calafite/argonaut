// author: Walter Linhares
// created: 2026-06-05
// modified: 2026-12-19
use colored::{ColoredString, Colorize};
use std::fmt::Display;

/// terminal ui formatting helpers for status messages, metadata, and test results.
pub struct Ui;

impl Ui {
    /// prints a prominent cyan section header surrounded by blank lines.
    pub fn section<S: Display>(title: S) {
        println!(
            "\n{} {}\n",
            "::".bold().cyan(),
            title.to_string().bold().cyan()
        );
    }

    /// prints an informational message prefixed with a cyan icon.
    pub fn info<S: Display>(msg: S) {
        println!("  {}  {}", "".cyan(), msg);
    }

    /// prints a success message prefixed with a green checkmark.
    pub fn ok<S: Display>(msg: S) {
        println!("  {}  {}", "✔".green(), msg);
    }

    /// prints an error message prefixed with a red cross.
    pub fn fail<S: Display>(msg: S) {
        println!("  {}  {}", "✘".red(), msg);
    }

    /// prints a warning message prefixed with a yellow warning icon.
    pub fn warn<S: Display>(msg: S) {
        println!("  {}  {}", "⚠".yellow(), msg);
    }

    /// prints a dimmed `[key]` label followed by its value.
    pub fn meta<K: Display, V: Display>(key: K, value: V) {
        println!("  {:<12} {}", format!("[{}]", key).dimmed(), value);
    }

    /// formats `nanos` into milliseconds and prints an execution timing line.
    pub fn time(nanos: u128) {
        let milliseconds = nanos as f64 / 1_000_000.0;
        println!(
            "  {}  {}",
            "⏱".dimmed(),
            format!("{milliseconds:.4} ms").dimmed()
        );
    }

    /// prints a formatted test result row with execution time in milliseconds.
    pub fn test_result(id: &str, code: &str, time_ms: f64, desc: &str) {
        Self::render_result(id, code, time_ms, None, desc);
    }

    /// prints a formatted test result row with execution time and optional peak memory usage.
    pub fn test_metric(id: &str, code: &str, time_ms: f64, peak_kb: Option<u64>, desc: &str) {
        Self::render_result(id, code, time_ms, peak_kb, desc);
    }

    /// renders a styled test case outcome row with runtime and optional memory metrics.
    fn render_result(
        id: &str,
        verdict_code: &str,
        time_ms: f64,
        peak_kb: Option<u64>,
        description: &str,
    ) {
        let (color_code, color_desc) = Self::style_outcome(verdict_code, description);
        let metrics = Self::format_metrics(time_ms, peak_kb);

        println!(
            "  [{}] {:<3} {} {}",
            id.cyan(),
            color_code,
            metrics.dimmed(),
            color_desc
        );
    }

    /// applies terminal color styling to a test verdict badge and its description.
    fn style_outcome(verdict_code: &str, description: &str) -> (ColoredString, ColoredString) {
        match verdict_code {
            "AC" => (verdict_code.green().bold(), description.green()),
            "WA" => (verdict_code.red().bold(), description.red()),
            "RTE" => (verdict_code.yellow().bold(), description.yellow()),
            "TLE" => (verdict_code.yellow().bold(), description.yellow()),
            "MLE" => (verdict_code.red().bold(), description.red()),
            _ => (verdict_code.magenta().bold(), description.magenta()),
        }
    }

    /// formats runtime in milliseconds and, when positive, peak RSS in KB or MB.
    fn format_metrics(time_ms: f64, peak_kb: Option<u64>) -> String {
        match peak_kb {
            Some(memory_kb) if memory_kb >= 1024 => {
                format!("({:.2} ms, {:.2} MB)", time_ms, memory_kb as f64 / 1024.0)
            }
            Some(memory_kb) if memory_kb > 0 => format!("({:.2} ms, {} KB)", time_ms, memory_kb),
            _ => format!("({:.2} ms)", time_ms),
        }
    }

    /// formats a byte count into a human-readable byte, kilobyte, or megabyte string.
    pub fn format_bytes(bytes: u64) -> String {
        /// number of bytes in a kibibyte for formatted size output.
        const KB: u64 = 1024;
        /// number of bytes in a mebibyte for formatted size output.
        const MB: u64 = 1024 * 1024;

        if bytes >= MB {
            format!("{:.2} MB", bytes as f64 / MB as f64)
        } else if bytes >= KB {
            format!("{:.2} KB", bytes as f64 / KB as f64)
        } else {
            format!("{} B", bytes)
        }
    }

    /// prints a truncated side-by-side comparison of expected and actual test outputs.
    pub fn test_diff(actual: &str, expected: &str) {
        let actual_preview = Self::truncate(actual.trim(), 100);
        let expected_preview = Self::truncate(expected.trim(), 100);

        println!("      {} {}", "Expected:".dimmed(), expected_preview);
        println!("      {} {}", "Actual:  ".dimmed(), actual_preview);
    }

    /// prints the aggregate pass count summary after a test suite completes.
    pub fn test_summary(passed: usize, total: usize) {
        println!(
            "\n  Passed {} / {} tests",
            passed.to_string().cyan(),
            total.to_string().cyan()
        );
    }

    /// collapses newlines into ` ↵ ` markers and truncates strings exceeding `max_chars`.
    fn truncate(text: &str, max_chars: usize) -> String {
        let mut flattened_text = text.replace('\n', " ↵ ");
        if flattened_text.chars().count() > max_chars {
            let end: usize = flattened_text
                .char_indices()
                .map(|(byte_index, _)| byte_index)
                .nth(max_chars)
                .unwrap_or(flattened_text.len());
            flattened_text.truncate(end);
            flattened_text.push_str("...");
        }
        flattened_text
    }
}

/// tests display formatting for runtime and byte metrics.
#[cfg(test)]
mod tests {
    use super::*;

    /// verifies runtime formatting omits zero or absent memory and scales memory_kb/mb thresholds.
    #[test]
    fn metrics_thresholds() {
        assert_eq!(Ui::format_metrics(12.345, None), "(12.35 ms)");
        assert_eq!(Ui::format_metrics(12.345, Some(0)), "(12.35 ms)");
        assert_eq!(Ui::format_metrics(12.345, Some(512)), "(12.35 ms, 512 KB)");
        assert_eq!(
            Ui::format_metrics(12.345, Some(1024)),
            "(12.35 ms, 1.00 MB)"
        );
        assert_eq!(Ui::format_metrics(1.5, Some(2560)), "(1.50 ms, 2.50 MB)");
    }

    /// verifies byte formatting scales byte, kilobyte, and megabyte boundaries accurately.
    #[test]
    fn byte_formatting() {
        assert_eq!(Ui::format_bytes(0), "0 B");
        assert_eq!(Ui::format_bytes(512), "512 B");
        assert_eq!(Ui::format_bytes(1024), "1.00 KB");
        assert_eq!(Ui::format_bytes(1536), "1.50 KB");
        assert_eq!(Ui::format_bytes(1024 * 1024), "1.00 MB");
    }
}
