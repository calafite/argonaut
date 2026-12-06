use super::*;

/// Maximum delimiter length permitted in a C++11 raw string literal.
const MAX_RAW_STRING_DELIM: usize = 16;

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

/// Tracks identifier and numeric literal boundaries in `State::Normal` so C++14 digit
/// separators are distinguished from character literals.
#[derive(Debug, Default, Clone, Copy)]
struct LiteralContext {
    /// Whether the scanner is currently inside a numeric literal.
    in_number: bool,
    /// Whether the current numeric literal has a `0x`/`0X` hexadecimal prefix.
    is_hex: bool,
    /// Whether the scanner is currently inside an identifier token.
    in_ident: bool,
    /// Most recently emitted character in `State::Normal`.
    prev_char: Option<char>,
}

impl LiteralContext {
    /// Clears all active literal tracking flags after leaving `State::Normal`.
    fn reset(&mut self) {
        self.in_number = false;
        self.is_hex = false;
        self.in_ident = false;
        self.prev_char = None;
    }

    /// Updates literal context after emitting an ordinary character in `State::Normal`.
    fn advance(&mut self, character: char) {
        if self.in_number {
            if self.prev_char == Some('0') && matches!(character, 'x' | 'X') {
                self.is_hex = true;
            }
            let is_exponent_sign = (character == '+' || character == '-')
                && if self.is_hex {
                    matches!(self.prev_char, Some('p' | 'P'))
                } else {
                    matches!(self.prev_char, Some('e' | 'E'))
                };
            let continues_number = character.is_ascii_alphanumeric()
                || character == UNDERSCORE
                || character == '.'
                || is_exponent_sign;
            if !continues_number {
                self.in_number = false;
                self.is_hex = false;
            }
        } else if self.in_ident {
            if !character.is_ascii_alphanumeric() && character != UNDERSCORE {
                self.in_ident = false;
            }
        } else if character.is_ascii_digit() {
            self.in_number = true;
            self.is_hex = false;
        } else if character.is_ascii_alphabetic() || character == UNDERSCORE {
            self.in_ident = true;
        }
        self.prev_char = Some(character);
    }
}

/// Strips C and C++ comments from `input` while preserving string, raw string, and character
/// literals as well as line breaks.
pub fn strip_comments(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut state = State::Normal;
    let mut context = LiteralContext::default();

    while let Some(character) = chars.next() {
        match state {
            State::SingleLineComment => {
                if character == LINE_BREAK {
                    state = State::Normal;
                    output.push(LINE_BREAK);
                }
            }
            State::MultiLineComment => {
                if character == STAR && chars.peek() == Some(&SLASH) {
                    chars.next();
                    state = State::Normal;
                    output.push(' ');
                } else if character == LINE_BREAK {
                    output.push(LINE_BREAK);
                }
            }
            State::String(quote) => {
                output.push(character);
                if character == BACKSLASH {
                    if let Some(next) = chars.next() {
                        output.push(next);
                    }
                } else if character == quote {
                    state = State::Normal;
                }
            }
            State::RawString(ref closing_seq) => {
                output.push(character);
                if output.ends_with(closing_seq) {
                    state = State::Normal;
                }
            }
            State::Normal => {
                let raw_closing = if character == 'R' && is_raw_string_prefix(&output) {
                    try_start_raw_string(&mut chars, &mut output)
                } else {
                    None
                };
                if let Some(closing_seq) = raw_closing {
                    context.reset();
                    state = State::RawString(closing_seq);
                    continue;
                }

                if character == QUOTE {
                    context.reset();
                    state = State::String(QUOTE);
                    output.push(QUOTE);
                } else if character == SINGLE_QUOTE {
                    output.push(SINGLE_QUOTE);
                    if context.in_number {
                        context.prev_char = Some(SINGLE_QUOTE);
                    } else {
                        context.reset();
                        state = State::String(SINGLE_QUOTE);
                    }
                } else if character == SLASH {
                    if chars.peek() == Some(&SLASH) {
                        chars.next();
                        context.reset();
                        state = State::SingleLineComment;
                    } else if chars.peek() == Some(&STAR) {
                        chars.next();
                        context.reset();
                        state = State::MultiLineComment;
                    } else {
                        output.push(character);
                        context.advance(character);
                    }
                } else {
                    output.push(character);
                    context.advance(character);
                }
            }
        }
    }
    output
}

/// Returns `true` if `c` can appear inside a C++ identifier or numeric literal.
fn is_ident_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == UNDERSCORE
}

/// Checks whether the characters immediately preceding `'R'` form a valid standalone or prefixed
/// (`u8`, `u`, `U`, `L`) raw string prefix.
fn is_raw_string_prefix(output: &str) -> bool {
    let last = match output.chars().last() {
        Some(character) => character,
        None => return true,
    };
    if !is_ident_char(last) {
        return true;
    }

    for prefix in ["u8", "u", "U", "L"] {
        if let Some(before) = output.strip_suffix(prefix) {
            return match before.chars().last() {
                Some(character) => !is_ident_char(character),
                None => true,
            };
        }
    }
    false
}

/// Attempts to parse `R"<delim>(` from `chars`, emitting the opening sequence into `output` and
/// returning the closing `)<delim>"` sequence on success.
fn try_start_raw_string(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    output: &mut String,
) -> Option<String> {
    if chars.peek() != Some(&QUOTE) {
        return None;
    }

    let mut lookahead = chars.clone();
    lookahead.next();

    let mut delimiter = String::new();
    let mut found_open_paren = false;

    for next_char in lookahead.by_ref() {
        if next_char == '(' {
            found_open_paren = true;
            break;
        }
        let invalid_delim = next_char.is_whitespace() || matches!(next_char, ')' | '\\');
        if invalid_delim || delimiter.chars().count() >= MAX_RAW_STRING_DELIM {
            return None;
        }
        delimiter.push(next_char);
    }

    if !found_open_paren {
        return None;
    }

    *chars = lookahead;
    output.push('R');
    output.push(QUOTE);
    output.push_str(&delimiter);
    output.push('(');

    Some(format!("){delimiter}\""))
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
