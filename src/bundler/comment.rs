// author: Walter Linhares
// created: 2026-06-23
// modified: 2026-12-19

use super::lexer::{LexUtil, LiteralState};
use super::*;

/// lexical state of the C++ comment stripper.
#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    /// normal C++ source text outside literals and comments.
    Normal,

    /// single- or double-quoted literal terminated by the stored delimiter.
    String(char),

    /// tracks a C++ raw string by its closing delimiter.
    RawString(String),

    /// single-line comment text ending at the next newline.
    SingleLineComment,

    /// multi-line block comment text ending at its closing marker.
    MultiLineComment,
}

/// strips C and C++ comments from input while preserving string, raw string, and character
/// literals as well as line breaks.
pub fn strip_comments(input: &str) -> String {
    let mut output = String::with_capacity(input.len());

    let mut state = State::Normal;

    let mut literal = LiteralState::default();

    let mut pos = 0usize;
    while pos < input.len() {
        let character = match input[pos..].chars().next() {
            Some(character) => character,
            None => break,
        };

        let next_pos = pos + character.len_utf8();
        match state {
            State::SingleLineComment => {
                if character == LINE_BREAK {
                    state = State::Normal;
                    output.push(LINE_BREAK);
                }
                pos = next_pos;
            }
            State::MultiLineComment => {
                if character == STAR && input[next_pos..].starts_with(SLASH) {
                    pos = next_pos + 1;
                    state = State::Normal;
                    output.push(' ');
                } else {
                    if character == LINE_BREAK {
                        output.push(LINE_BREAK);
                    }
                    pos = next_pos;
                }
            }
            State::String(quote) => {
                output.push(character);
                if character == BACKSLASH {
                    if let Some(escaped) = input[next_pos..].chars().next() {
                        output.push(escaped);
                        pos = next_pos + escaped.len_utf8();
                        continue;
                    }
                } else if character == quote {
                    state = State::Normal;
                }
                pos = next_pos;
            }
            State::RawString(ref closing) => {
                output.push(character);
                if output.ends_with(closing) {
                    state = State::Normal;
                }
                pos = next_pos;
            }
            State::Normal => {
                let raw_open = if character == 'R' && LexUtil::raw_prefix(&output) {
                    start_raw(&input[next_pos..], &mut output)
                } else {
                    None
                };
                if let Some((closing, used)) = raw_open {
                    literal.reset();
                    state = State::RawString(closing);
                    pos = next_pos + used;
                    continue;
                }

                if character == QUOTE {
                    literal.reset();
                    state = State::String(QUOTE);
                    output.push(QUOTE);
                    pos = next_pos;
                } else if character == SINGLE_QUOTE {
                    output.push(SINGLE_QUOTE);
                    if literal.in_number() {
                        literal.advance(SINGLE_QUOTE);
                    } else {
                        literal.reset();
                        state = State::String(SINGLE_QUOTE);
                    }
                    pos = next_pos;
                } else if character == SLASH && input[next_pos..].starts_with(SLASH) {
                    pos = next_pos + 1;
                    literal.reset();
                    state = State::SingleLineComment;
                } else if character == SLASH && input[next_pos..].starts_with(STAR) {
                    pos = next_pos + 1;
                    literal.reset();
                    state = State::MultiLineComment;
                } else {
                    output.push(character);
                    literal.advance(character);
                    pos = next_pos;
                }
            }
        }
    }
    output
}

/// identifies a raw-string delimiter at the current source position and records its opening text.
/// returns the closing marker and consumed byte count, or no result when the delimiter is invalid.
fn start_raw(after_r: &str, output: &mut String) -> Option<(String, usize)> {
    let (closing, used) = LexUtil::parse_delim(after_r)?;
    output.push('R');
    output.push_str(&after_r[..used]);
    Some((closing, used))
}

#[cfg(test)]
/// unit tests for comment removal.
mod tests {

    use super::strip_comments;

    /// verifies standard single-line and block comment stripping while preserving string literals.
    #[test]
    fn comment_strings() {
        let input = "int a = 1; // line\nconst char* s = \"// not /* a */ comment\"; /* block */\nint b = 2;\n";

        let expected = "int a = 1; \nconst char* s = \"// not /* a */ comment\";  \nint b = 2;\n";
        assert_eq!(strip_comments(input), expected);
    }

    /// verifies that raw string literals and their supported prefixes preserve comment-like text.
    #[test]
    fn raw_comments() {
        let input = concat!(
            "auto a = R\"tag(// keep /* me */ \")tag\" // strip\n",
            "auto b = u8R\"(// keep)\" /* strip */;\n",
            "auto c = uR\"(/* keep */)\";\n",
            "auto d = UR\"(// keep)\";\n",
            "auto e = LR\"(// keep)\";\n",
            "auto f = fooR\"tag(a)\" /* strip */;\n",
            "auto g = foouR\"tag(a)\" /* strip */;\n",
        );

        let stripped = strip_comments(input);
        assert!(stripped.contains("R\"tag(// keep /* me */ \")tag\""));
        assert!(stripped.contains("u8R\"(// keep)\""));
        assert!(stripped.contains("uR\"(/* keep */)\""));
        assert!(stripped.contains("UR\"(// keep)\""));
        assert!(stripped.contains("LR\"(// keep)\""));
        assert!(stripped.contains("fooR\"tag(a)\""));
        assert!(stripped.contains("foouR\"tag(a)\""));
        assert!(!stripped.contains("// strip"));
        assert!(!stripped.contains("/* strip */"));
    }

    /// verifies digit separators do not start character literals and prefixed characters remain intact.
    #[test]
    fn numeric_comments() {
        let input = concat!(
            "long long x = 1'000'000; // c1\n",
            "int h = 0xFF'AA + 0b1010'0101; // c2\n",
            "double d = 1.5e-1'0; // c3\n",
            "char c0 = 'a'; // c4\n",
            "char16_t c1 = u'a'; // c5\n",
            "char32_t c2 = U'a'; // c6\n",
            "wchar_t c3 = L'a'; // c7\n",
            "auto c4 = u8'a'; // c8\n",
            "char q = u8'\"'; // c9\n",
        );

        let stripped = strip_comments(input);
        assert!(stripped.contains("1'000'000;"));
        assert!(stripped.contains("0xFF'AA + 0b1010'0101;"));
        assert!(stripped.contains("1.5e-1'0;"));
        assert!(stripped.contains("u8'a';"));
        assert!(stripped.contains("u8'\"';"));
        for idx in 1..=9 {
            assert!(!stripped.contains(&format!("// c{idx}")));
        }
    }
}
