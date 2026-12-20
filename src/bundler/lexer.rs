// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19

use super::{SINGLE_QUOTE, UNDERSCORE};

/// maximum delimiter length permitted in a C++ raw string literal.
pub const MAX_DELIM: usize = 16;

/// tracks identifier and numeric literal boundaries so digit separators are distinguished from
/// character literal delimiters.
#[derive(Debug, Default, Clone, Copy)]
pub struct LiteralState {
    /// whether the scanner is currently inside a numeric literal.
    in_number: bool,

    /// whether the current numeric literal uses hexadecimal notation.
    is_hex: bool,

    /// whether the scanner is currently inside an identifier token.
    in_ident: bool,

    /// most recently emitted character in normal source text.
    prev_char: Option<char>,
}

impl LiteralState {
    /// clears all active literal tracking flags after leaving normal source text.
    pub fn reset(&mut self) {
        self.in_number = false;
        self.is_hex = false;
        self.in_ident = false;
        self.prev_char = None;
    }

    /// returns true when the scanner is currently inside a numeric literal.
    pub fn in_number(&self) -> bool {
        self.in_number
    }

    /// updates literal tracking after emitting character in normal source text.
    pub fn advance(&mut self, character: char) {
        if self.in_number {
            if self.prev_char == Some('0') && matches!(character, 'x' | 'X') {
                self.is_hex = true;
            }

            let exp_prev = if self.is_hex {
                matches!(self.prev_char, Some('p' | 'P'))
            } else {
                matches!(self.prev_char, Some('e' | 'E'))
            };

            let exp_sign = (character == '+' || character == '-') && exp_prev;

            let keep_num = character.is_ascii_alphanumeric()
                || character == UNDERSCORE
                || character == '.'
                || character == SINGLE_QUOTE
                || exp_sign;
            if !keep_num {
                self.in_number = false;
                self.is_hex = false;
            }
        } else if self.in_ident {
            if !LexUtil::is_ident(character) {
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

/// shared C++ lexical helpers used across comment stripping, local stripping, and minification.
pub struct LexUtil;
impl LexUtil {
    /// returns true when character is valid inside a C++ identifier or numeric literal body.
    pub fn is_ident(character: char) -> bool {
        character.is_ascii_alphanumeric() || character == UNDERSCORE
    }

    /// returns whether a raw-string prefix is valid without extending a preceding identifier.
    pub fn raw_prefix(emitted: &str) -> bool {
        let last = match emitted.chars().last() {
            Some(character) => character,
            None => return true,
        };
        if !Self::is_ident(last) {
            return true;
        }

        for prefix in ["u8", "u", "U", "L"] {
            if let Some(before) = emitted.strip_suffix(prefix) {
                return match before.chars().last() {
                    Some(character) => !Self::is_ident(character),
                    None => true,
                };
            }
        }
        false
    }

    /// parses a valid raw-string delimiter and returns its closing marker with the consumed byte count,
    /// or no result when the opening delimiter is invalid.
    pub fn parse_delim(rest: &str) -> Option<(String, usize)> {
        let after_quote = rest.strip_prefix(super::QUOTE)?;

        let mut delimiter = String::new();
        for (char_count, character) in after_quote.chars().enumerate() {
            if character == '(' {
                let used = 1 + delimiter.len() + 1;

                let closing = format!("){delimiter}\"");
                return Some((closing, used));
            }

            let bad_char = character.is_whitespace() || matches!(character, ')' | '\\');
            if bad_char || char_count >= MAX_DELIM {
                return None;
            }
            delimiter.push(character);
        }
        None
    }
}
