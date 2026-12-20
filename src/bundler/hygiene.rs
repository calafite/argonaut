// author: Walter Linhares
// created: 2026-12-20
// modified: 2026-12-20
//! comment stripping, trailing-space trimming, and blank-line normalization for bundled source.

use super::comment::strip_comments;

/// stateless source-hygiene helpers applied to assembled bundle blocks.
pub struct BundleHygiene;

impl BundleHygiene {
    /// strips comments from `text` while preserving string and raw-string literals, then trims
    /// trailing horizontal whitespace from each line while keeping line endings intact.
    pub fn strip_block(text: &str) -> String {
        let stripped = strip_comments(text);
        let mut output = String::with_capacity(stripped.len());
        for line in stripped.split_inclusive('\n') {
            match line.strip_suffix('\n') {
                Some(body) => match body.strip_suffix('\r') {
                    Some(trimmed_cr) => {
                        output.push_str(trimmed_cr.trim_end_matches([' ', '\t']));
                        output.push_str("\r\n");
                    }
                    None => {
                        output.push_str(body.trim_end_matches([' ', '\t']));
                        output.push('\n');
                    }
                },
                None => output.push_str(line.trim_end_matches([' ', '\t'])),
            }
        }
        output
    }

    /// collapses any run of three or more consecutive newlines down to two newlines in a single
    /// linear pass, normalizing CRLF line endings.
    pub fn collapse_blanks(text: &str) -> String {
        let mut output = String::with_capacity(text.len());
        let mut newline_run = 0usize;
        let mut chars = text.chars().peekable();
        while let Some(character) = chars.next() {
            if character == '\r' && chars.peek() == Some(&'\n') {
                continue;
            }
            if character == '\n' {
                newline_run += 1;
                if newline_run <= 2 {
                    output.push('\n');
                }
            } else {
                newline_run = 0;
                output.push(character);
            }
        }
        output
    }
}

#[cfg(test)]
/// unit tests for bundle source hygiene passes.
mod tests {
    use super::BundleHygiene;

    /// verifies comment removal preserves raw strings and trims trailing spaces per line.
    #[test]
    fn strip_raw() {
        let input = concat!(
            "int alpha = 1;   // comment\n",
            "const char* raw = R\"tag(// keep /* me */)tag\";\t \n",
            "int beta = 2; /* block */\t\n",
        );

        let cleaned = BundleHygiene::strip_block(input);
        assert_eq!(
            cleaned,
            concat!(
                "int alpha = 1;\n",
                "const char* raw = R\"tag(// keep /* me */)tag\";\n",
                "int beta = 2;\n",
            )
        );
    }

    /// verifies runs of 3, 4, and 10 newlines collapse uniformly to 2 newlines.
    #[test]
    fn collapse_runs() {
        assert_eq!(BundleHygiene::collapse_blanks("a\n\nb"), "a\n\nb");
        assert_eq!(BundleHygiene::collapse_blanks("a\n\n\nb"), "a\n\nb");
        assert_eq!(BundleHygiene::collapse_blanks("a\n\n\n\nb"), "a\n\nb");
        assert_eq!(
            BundleHygiene::collapse_blanks("a\n\n\n\n\n\n\n\n\n\nb"),
            "a\n\nb"
        );
        assert_eq!(BundleHygiene::collapse_blanks("a\r\n\r\n\r\nb"), "a\n\nb");
    }
}
