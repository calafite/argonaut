// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19

//! minifier tokenization of c++ source.

use super::*;

impl Minifier {
    /// scans C++ source into lexical tokens while discarding comments.
    pub(super) fn lex_cpp(input: &str) -> Vec<Token> {
        let mut tokens = Vec::new();

        let mut rest = input;

        let mut line_start = true;
        while let Some(character) = rest.chars().next() {
            if character == LINE_BREAK {
                line_start = true;
                rest = &rest[1..];
                continue;
            }

            if character.is_whitespace() {
                rest = &rest[character.len_utf8()..];
                continue;
            }

            if character == HASH && line_start {
                let macro_text = Self::consume_macro(&mut rest);
                tokens.push(Token::Preproc(macro_text));
                line_start = true;
                continue;
            }
            line_start = false;
            if rest.starts_with("//") {
                rest = &rest[2..];
                Self::skip_line(&mut rest, &mut line_start);
                continue;
            }

            if rest.starts_with("/*") {
                rest = &rest[2..];
                Self::skip_block(&mut rest);
                continue;
            }

            if character == QUOTE {
                let literal = Self::consume_literal(&mut rest, QUOTE);
                tokens.push(Token::StringLiteral(literal));
                continue;
            }

            if character == SINGLE_QUOTE {
                let literal = Self::consume_literal(&mut rest, SINGLE_QUOTE);
                tokens.push(Token::CharLiteral(literal));
                continue;
            }

            let raw_string = if matches!(character, 'R' | 'u' | 'U' | 'L') {
                Self::consume_raw(&mut rest)
            } else {
                None
            };
            if let Some(raw_string) = raw_string {
                tokens.push(Token::StringLiteral(raw_string));
                continue;
            }

            if character.is_ascii_digit() {
                let number = Self::consume_number(&mut rest);
                tokens.push(Token::Word(number));
                continue;
            }

            if character.is_alphanumeric() || character == UNDERSCORE {
                let word = Self::consume_word(&mut rest);
                tokens.push(Token::Word(word));
                continue;
            }

            let punctuation = Self::consume_punct(&mut rest);
            if !punctuation.is_empty() {
                tokens.push(Token::Punctuation(punctuation));
            }
        }
        tokens
    }

    /// recognizes supported C++ raw-string prefixes and consumes the complete literal.
    pub(super) fn consume_raw(rest: &mut &str) -> Option<String> {
        let prefix_len = if rest.starts_with("R\"") {
            1
        } else if rest.starts_with("u8R\"") {
            3
        } else if rest.starts_with("uR\"") || rest.starts_with("UR\"") || rest.starts_with("LR\"") {
            2
        } else {
            return None;
        };

        let (closing, used) = LexUtil::parse_delim(&rest[prefix_len..])?;

        let body_start = prefix_len + used;

        let body = &rest[body_start..];

        let consumed = match body.find(&closing) {
            Some(end_idx) => body_start + end_idx + closing.len(),
            None => rest.len(),
        };

        let raw = rest[..consumed].to_string();
        *rest = &rest[consumed..];
        Some(raw)
    }

    /// consumes a C++ numeric literal, including digit separators, fractional parts,
    /// exponent signs, and suffixes as one token.
    pub(super) fn consume_number(rest: &mut &str) -> String {
        let mut pos = 0usize;

        let mut is_hex = false;

        let mut prev_char: Option<char> = None;
        while pos < rest.len() {
            let next = match rest[pos..].chars().next() {
                Some(character) => character,
                None => break,
            };
            if pos == 1 && prev_char == Some('0') && matches!(next, 'x' | 'X') {
                is_hex = true;
            }

            let exp_prev = if is_hex {
                matches!(prev_char, Some('p' | 'P'))
            } else {
                matches!(prev_char, Some('e' | 'E'))
            };

            let exp_sign = (next == '+' || next == '-') && exp_prev;

            let is_dot = if next == '.' {
                !rest[pos + 1..].starts_with('.')
            } else {
                false
            };

            let keep = next.is_ascii_alphanumeric()
                || next == UNDERSCORE
                || next == SINGLE_QUOTE
                || is_dot
                || exp_sign;
            if !keep {
                break;
            }
            pos += next.len_utf8();
            prev_char = Some(next);
        }

        let number = rest[..pos].to_string();
        *rest = &rest[pos..];
        number
    }

    /// consumes a maximal-munch C++ multi-character operator or single punctuation character.
    pub(super) fn consume_punct(rest: &mut &str) -> String {
        for multi_op in MULTI_CHAR_OPS {
            if rest.starts_with(multi_op) {
                let matched = (*multi_op).to_string();
                *rest = &rest[multi_op.len()..];
                return matched;
            }
        }

        match rest.chars().next() {
            Some(character) => {
                let len = character.len_utf8();

                let punctuation = rest[..len].to_string();
                *rest = &rest[len..];
                punctuation
            }
            None => String::new(),
        }
    }

    /// skips the remaining text of a single-line comment.
    pub(super) fn skip_line(rest: &mut &str, line_start: &mut bool) {
        match rest.find(LINE_BREAK) {
            Some(idx) => {
                *rest = &rest[idx + 1..];
                *line_start = true;
            }
            None => *rest = "",
        }
    }

    /// skips the remaining text of a block comment.
    pub(super) fn skip_block(rest: &mut &str) {
        match rest.find("*/") {
            Some(idx) => *rest = &rest[idx + 2..],
            None => *rest = "",
        }
    }

    /// consumes a preprocessor directive line including backslash-escaped line continuations.
    pub(super) fn consume_macro(rest: &mut &str) -> String {
        let mut pos = 0usize;
        while pos < rest.len() {
            let character = match rest[pos..].chars().next() {
                Some(character) => character,
                None => break,
            };
            pos += character.len_utf8();
            if character == LINE_BREAK {
                break;
            }

            if character != BACKSLASH {
                continue;
            }

            let tail = &rest[pos..];
            if tail.starts_with(LINE_BREAK) {
                pos += 1;
            } else if tail.starts_with("\r\n") {
                pos += 2;
            } else if tail.starts_with(CARRIAGE_RETURN) {
                pos += 1;
            }
        }

        let directive = rest[..pos].to_string();
        *rest = &rest[pos..];
        directive
    }

    /// consumes a quoted string or character literal respecting backslash escapes.
    pub(super) fn consume_literal(rest: &mut &str, delimiter: char) -> String {
        let mut pos = match rest.chars().next() {
            Some(character) => character.len_utf8(),
            None => return String::new(),
        };

        let mut escape = false;
        while pos < rest.len() {
            let character = match rest[pos..].chars().next() {
                Some(character) => character,
                None => break,
            };
            pos += character.len_utf8();
            if escape {
                escape = false;
            } else if character == BACKSLASH {
                escape = true;
            } else if character == delimiter {
                break;
            }
        }

        let literal = rest[..pos].to_string();
        *rest = &rest[pos..];
        literal
    }

    /// consumes an identifier or keyword composed of alphanumeric and underscore characters.
    pub(super) fn consume_word(rest: &mut &str) -> String {
        let end = rest
            .find(|character: char| !(character.is_alphanumeric() || character == UNDERSCORE))
            .unwrap_or(rest.len());
        let word = rest[..end].to_string();
        *rest = &rest[end..];
        word
    }
}
