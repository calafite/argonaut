use colored::{ColoredString, Colorize};
use std::fmt::Display;

/// Terminal UI formatting helpers for status messages, metadata, and test results.
pub struct Ui;

impl Ui {
    /// Prints a prominent cyan section header surrounded by blank lines.
    pub fn section<S: Display>(title: S) {
        println!(
            "\n{} {}\n",
            "::".bold().cyan(),
            title.to_string().bold().cyan()
        );
    }

    /// Prints an informational message prefixed with a cyan icon.
    pub fn info<S: Display>(msg: S) {
        println!("  {}  {}", "".cyan(), msg);
    }

    /// Prints a success message prefixed with a green checkmark.
    pub fn ok<S: Display>(msg: S) {
        println!("  {}  {}", "✔".green(), msg);
    }

    /// Prints an error message prefixed with a red cross.
    pub fn fail<S: Display>(msg: S) {
        println!("  {}  {}", "✘".red(), msg);
    }

    /// Prints a warning message prefixed with a yellow warning icon.
    pub fn warn<S: Display>(msg: S) {
        println!("  {}  {}", "⚠".yellow(), msg);
    }

    /// Prints a dimmed `[key]` label followed by its value.
    pub fn meta<K: Display, V: Display>(key: K, value: V) {
        println!("  {:<12} {}", format!("[{}]", key).dimmed(), value);
    }

    /// Formats `nanos` into milliseconds and prints an execution timing line.
    pub fn time(nanos: u128) {
        let ms = nanos as f64 / 1_000_000.0;
        println!("  {}  {}", "⏱".dimmed(), format!("{ms:.4} ms").dimmed());
    }

    /// Prints a formatted test result row with execution time in milliseconds.
    pub fn test_result(id: &str, code: &str, time_ms: f64, desc: &str) {
        Self::render_result(id, code, time_ms, None, desc);
    }

    /// Prints a formatted test result row with execution time and optional peak memory usage.
    pub fn test_metric(id: &str, code: &str, time_ms: f64, peak_kb: Option<u64>, desc: &str) {
        Self::render_result(id, code, time_ms, peak_kb, desc);
    }

    /// Renders a styled test case outcome row with runtime and optional memory metrics.
    fn render_result(id: &str, code: &str, time_ms: f64, peak_kb: Option<u64>, desc: &str) {
        let (color_code, color_desc) = Self::style_outcome(code, desc);
        let metrics = Self::format_metrics(time_ms, peak_kb);

        println!(
            "  [{}] {:<3} {} {}",
            id.cyan(),
            color_code,
            metrics.dimmed(),
            color_desc
        );
    }

    /// Applies terminal color styling to a test verdict badge and its description.
    fn style_outcome(code: &str, desc: &str) -> (ColoredString, ColoredString) {
        match code {
            "AC" => (code.green().bold(), desc.green()),
            "WA" => (code.red().bold(), desc.red()),
            "RTE" => (code.yellow().bold(), desc.yellow()),
            "TLE" => (code.yellow().bold(), desc.yellow()),
            "MLE" => (code.red().bold(), desc.red()),
            _ => (code.magenta().bold(), desc.magenta()),
        }
    }

    /// Formats runtime in milliseconds and, when positive, peak RSS in KB or MB.
    fn format_metrics(time_ms: f64, peak_kb: Option<u64>) -> String {
        match peak_kb {
            Some(kb) if kb >= 1024 => {
                format!("({:.2} ms, {:.2} MB)", time_ms, kb as f64 / 1024.0)
            }
            Some(kb) if kb > 0 => format!("({:.2} ms, {} KB)", time_ms, kb),
            _ => format!("({:.2} ms)", time_ms),
        }
    }

    /// Formats a byte count into a human-readable `B`, `KB`, or `MB` string.
    pub fn format_bytes(bytes: u64) -> String {
        const KB: u64 = 1024;
        const MB: u64 = 1024 * 1024;

        if bytes >= MB {
            format!("{:.2} MB", bytes as f64 / MB as f64)
        } else if bytes >= KB {
            format!("{:.2} KB", bytes as f64 / KB as f64)
        } else {
            format!("{} B", bytes)
        }
    }

    /// Prints a truncated side-by-side comparison of expected and actual test outputs.
    pub fn test_diff(actual: &str, expected: &str) {
        let actual_trunc = Self::truncate(actual.trim(), 100);
        let expected_trunc = Self::truncate(expected.trim(), 100);

        println!("      {} {}", "Expected:".dimmed(), expected_trunc);
        println!("      {} {}", "Actual:  ".dimmed(), actual_trunc);
    }

    /// Prints the aggregate pass count summary after a test suite completes.
    pub fn test_summary(passed: usize, total: usize) {
        println!(
            "\n  Passed {} / {} tests",
            passed.to_string().cyan(),
            total.to_string().cyan()
        );
    }

    /// Collapses newlines into ` ↵ ` markers and truncates strings exceeding `max_chars`.
    fn truncate(text: &str, max_chars: usize) -> String {
        let mut flat = text.replace('\n', " ↵ ");
        if flat.chars().count() > max_chars {
            let end: usize = flat
                .char_indices()
                .map(|(idx, _)| idx)
                .nth(max_chars)
                .unwrap_or(flat.len());
            flat.truncate(end);
            flat.push_str("...");
        }
        flat
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies `format_metrics` omits zero or absent memory and scales KB/MB thresholds.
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

    /// Verifies `format_bytes` scales `B`, `KB`, and `MB` boundaries accurately.
    #[test]
    fn byte_formatting() {
        assert_eq!(Ui::format_bytes(0), "0 B");
        assert_eq!(Ui::format_bytes(512), "512 B");
        assert_eq!(Ui::format_bytes(1024), "1.00 KB");
        assert_eq!(Ui::format_bytes(1536), "1.50 KB");
        assert_eq!(Ui::format_bytes(1024 * 1024), "1.00 MB");
    }
}
