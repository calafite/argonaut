use super::{SINGLE_QUOTE, UNDERSCORE};

/// Maximum delimiter length permitted in a C++11 raw string literal.
pub const MAX_DELIM: usize = 16;

/// Tracks identifier and numeric literal boundaries in normal C++ source text so C++14 digit
/// separators are distinguished from character literals.
#[derive(Debug, Default, Clone, Copy)]
pub struct LiteralState {
    /// Whether the scanner is currently inside a numeric literal.
    in_number: bool,
    /// Whether the current numeric literal has a `0x` or `0X` hexadecimal prefix.
    is_hex: bool,
    /// Whether the scanner is currently inside an identifier token.
    in_ident: bool,
    /// Most recently emitted character in normal source text.
    prev_char: Option<char>,
}

impl LiteralState {
    /// Clears all active literal tracking flags after leaving normal source text.
    pub fn reset(&mut self) {
        self.in_number = false;
        self.is_hex = false;
        self.in_ident = false;
        self.prev_char = None;
    }

    /// Returns `true` when the scanner is currently inside a numeric literal.
    pub fn in_number(&self) -> bool {
        self.in_number
    }

    /// Updates literal tracking after emitting `ch` in normal source text.
    pub fn advance(&mut self, ch: char) {
        if self.in_number {
            if self.prev_char == Some('0') && matches!(ch, 'x' | 'X') {
                self.is_hex = true;
            }
            let exp_prev = if self.is_hex {
                matches!(self.prev_char, Some('p' | 'P'))
            } else {
                matches!(self.prev_char, Some('e' | 'E'))
            };
            let exp_sign = (ch == '+' || ch == '-') && exp_prev;
            let keep_num = ch.is_ascii_alphanumeric()
                || ch == UNDERSCORE
                || ch == '.'
                || ch == SINGLE_QUOTE
                || exp_sign;
            if !keep_num {
                self.in_number = false;
                self.is_hex = false;
            }
        } else if self.in_ident {
            if !LexUtil::is_ident(ch) {
                self.in_ident = false;
            }
        } else if ch.is_ascii_digit() {
            self.in_number = true;
            self.is_hex = false;
        } else if ch.is_ascii_alphabetic() || ch == UNDERSCORE {
            self.in_ident = true;
        }
        self.prev_char = Some(ch);
    }
}

/// Shared C++ lexical helpers used across comment stripping, `LOCAL` stripping, and minification.
pub struct LexUtil;

impl LexUtil {
    /// Returns `true` when `ch` is valid inside a C++ identifier or numeric literal body.
    pub fn is_ident(ch: char) -> bool {
        ch.is_ascii_alphanumeric() || ch == UNDERSCORE
    }

    /// Checks whether the text preceding `'R'` forms a valid standalone or prefixed (`u8`, `u`,
    /// `U`, `L`) raw string literal prefix without unrelated identifier continuation.
    pub fn raw_prefix(emitted: &str) -> bool {
        let last = match emitted.chars().last() {
            Some(ch) => ch,
            None => return true,
        };
        if !Self::is_ident(last) {
            return true;
        }

        for prefix in ["u8", "u", "U", "L"] {
            if let Some(before) = emitted.strip_suffix(prefix) {
                return match before.chars().last() {
                    Some(ch) => !Self::is_ident(ch),
                    None => true,
                };
            }
        }
        false
    }

    /// Parses a raw-string opening `"<delim>(` from `rest`, returning `(closing_seq,
    /// consumed_bytes)` on success.
    pub fn parse_delim(rest: &str) -> Option<(String, usize)> {
        let after_quote = rest.strip_prefix(super::QUOTE)?;
        let mut delimiter = String::new();

        for (char_count, ch) in after_quote.chars().enumerate() {
            if ch == '(' {
                let used = 1 + delimiter.len() + 1;
                let closing = format!("){delimiter}\"");
                return Some((closing, used));
            }
            let bad_char = ch.is_whitespace() || matches!(ch, ')' | '\\');
            if bad_char || char_count >= MAX_DELIM {
                return None;
            }
            delimiter.push(ch);
        }

        None
    }
}
