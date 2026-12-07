use super::lexer::{LexUtil, LiteralState};
use super::*;

/// Lexical state of the C++ comment stripper.
#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    /// Normal C++ source text outside literals and comments.
    Normal,
    /// Single- or double-quoted literal terminated by the stored delimiter.
    String(char),
    /// C++11 raw string literal storing its closing `)<delim>"` sequence.
    RawString(String),
    /// Single-line `//` comment running until the next newline.
    SingleLineComment,
    /// Block `/* ... */` comment running until `*/`.
    MultiLineComment,
}

/// Strips C and C++ comments from `input` while preserving string, raw string, and character
/// literals as well as line breaks.
pub fn strip_comments(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut state = State::Normal;
    let mut literal = LiteralState::default();
    let mut pos = 0usize;

    while pos < input.len() {
        let ch = match input[pos..].chars().next() {
            Some(ch) => ch,
            None => break,
        };
        let next_pos = pos + ch.len_utf8();

        match state {
            State::SingleLineComment => {
                if ch == LINE_BREAK {
                    state = State::Normal;
                    output.push(LINE_BREAK);
                }
                pos = next_pos;
            }
            State::MultiLineComment => {
                if ch == STAR && input[next_pos..].starts_with(SLASH) {
                    pos = next_pos + 1;
                    state = State::Normal;
                    output.push(' ');
                } else {
                    if ch == LINE_BREAK {
                        output.push(LINE_BREAK);
                    }
                    pos = next_pos;
                }
            }
            State::String(quote) => {
                output.push(ch);
                if ch == BACKSLASH {
                    if let Some(escaped) = input[next_pos..].chars().next() {
                        output.push(escaped);
                        pos = next_pos + escaped.len_utf8();
                        continue;
                    }
                } else if ch == quote {
                    state = State::Normal;
                }
                pos = next_pos;
            }
            State::RawString(ref closing) => {
                output.push(ch);
                if output.ends_with(closing) {
                    state = State::Normal;
                }
                pos = next_pos;
            }
            State::Normal => {
                let raw_open = if ch == 'R' && LexUtil::raw_prefix(&output) {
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

                if ch == QUOTE {
                    literal.reset();
                    state = State::String(QUOTE);
                    output.push(QUOTE);
                    pos = next_pos;
                } else if ch == SINGLE_QUOTE {
                    output.push(SINGLE_QUOTE);
                    if literal.in_number() {
                        literal.advance(SINGLE_QUOTE);
                    } else {
                        literal.reset();
                        state = State::String(SINGLE_QUOTE);
                    }
                    pos = next_pos;
                } else if ch == SLASH && input[next_pos..].starts_with(SLASH) {
                    pos = next_pos + 1;
                    literal.reset();
                    state = State::SingleLineComment;
                } else if ch == SLASH && input[next_pos..].starts_with(STAR) {
                    pos = next_pos + 1;
                    literal.reset();
                    state = State::MultiLineComment;
                } else {
                    output.push(ch);
                    literal.advance(ch);
                    pos = next_pos;
                }
            }
        }
    }
    output
}

/// Attempts to parse `"<delim>(` from `after_r`, emitting `R"<delim>(` into `output` and
/// returning `(closing_seq, consumed_bytes)` on success.
fn start_raw(after_r: &str, output: &mut String) -> Option<(String, usize)> {
    let (closing, used) = LexUtil::parse_delim(after_r)?;
    output.push('R');
    output.push_str(&after_r[..used]);
    Some((closing, used))
}

#[cfg(test)]
/// Unit tests for [`strip_comments`].
mod tests {
    use super::strip_comments;

    /// Verifies standard single-line and block comment stripping while preserving string literals.
    #[test]
    fn strip_comments_preserves_strings_and_removes_comments() {
        let input = "int a = 1; // line\nconst char* s = \"// not /* a */ comment\"; /* block */\nint b = 2;\n";
        let expected = "int a = 1; \nconst char* s = \"// not /* a */ comment\";  \nint b = 2;\n";
        assert_eq!(strip_comments(input), expected);
    }

    /// Verifies C++11 raw string literals and prefixes keep comment-like text verbatim.
    #[test]
    fn strip_comments_preserves_raw_string_literals() {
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

    /// Verifies C++14 digit separators do not mis-trigger character literal mode while prefixed
    /// character literals still enter character literal mode.
    #[test]
    fn strip_comments_handles_digit_separators_and_prefixed_chars() {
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
