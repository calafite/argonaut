// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-20

//! minifier tokenization and preprocessor directive compaction.

use super::*;

impl Minifier {
    /// scans C++ source into lexical tokens while discarding comments.
    pub(super) fn lex_cpp(input: &str) -> Vec<Token> {
        Self::lex_source(input, false)
    }

    /// scans C++ source into lexical tokens, optionally stripping C++14 digit separators.
    pub(super) fn lex_source(input: &str, strip_digits: bool) -> Vec<Token> {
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
                let mut literal = Self::consume_literal(&mut rest, QUOTE);
                Self::attach_suffix(&mut rest, &mut literal);
                tokens.push(Token::StringLiteral(literal));
                continue;
            }

            if character == SINGLE_QUOTE {
                let mut literal = Self::consume_literal(&mut rest, SINGLE_QUOTE);
                Self::attach_suffix(&mut rest, &mut literal);
                tokens.push(Token::CharLiteral(literal));
                continue;
            }

            if matches!(character, 'R' | 'u' | 'U' | 'L') {
                if let Some(mut raw_string) = Self::consume_raw(&mut rest) {
                    Self::attach_suffix(&mut rest, &mut raw_string);
                    tokens.push(Token::StringLiteral(raw_string));
                    continue;
                }
                if let Some((literal, is_char)) = Self::consume_prefixed(&mut rest) {
                    if is_char {
                        tokens.push(Token::CharLiteral(literal));
                    } else {
                        tokens.push(Token::StringLiteral(literal));
                    }
                    continue;
                }
            }

            if character.is_ascii_digit() {
                let number = Self::consume_number(&mut rest);
                let final_number = if strip_digits {
                    Self::strip_separators(&number)
                } else {
                    number
                };
                tokens.push(Token::Word(final_number));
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

    /// strips C++14 single-quote digit separators from a numeric literal token.
    pub(super) fn strip_separators(number: &str) -> String {
        number
            .chars()
            .filter(|&character| character != SINGLE_QUOTE)
            .collect()
    }

    /// compacts a preprocessor directive line by stripping comments, normalizing directive
    /// headers, preserving function-like vs. object-like `#define` syntax, and collapsing runs
    /// of horizontal whitespace outside literals.
    pub(super) fn compact_preproc(line: &str) -> String {
        let uncommented = Self::strip_comments(line);
        let trimmed = uncommented.trim_end_matches([' ', '\t', '\r', '\n']);
        let after_lead = trimmed.trim_start_matches([' ', '\t']);
        let after_hash = match after_lead.strip_prefix(HASH) {
            Some(rest) => rest.trim_start_matches([' ', '\t']),
            None => return Self::collapse_spaces(after_lead),
        };

        let name_end = after_hash
            .find(|character: char| !LexUtil::is_ident(character))
            .unwrap_or(after_hash.len());
        let directive = &after_hash[..name_end];
        let tail = &after_hash[name_end..];
        if directive.is_empty() {
            let compacted = Self::collapse_spaces(tail);
            return format!("#{compacted}");
        }

        if matches!(directive, "include" | "include_next") {
            let skipped = tail.trim_start_matches([' ', '\t']);
            let body = Self::collapse_include(skipped);
            if skipped.starts_with('<') || skipped.starts_with(QUOTE) {
                return format!("#{directive}{body}");
            }
            return if body.is_empty() {
                format!("#{directive}")
            } else {
                format!("#{directive} {body}")
            };
        }

        if directive == "define" {
            let after_define = tail.trim_start_matches([' ', '\t']);
            let macro_end = after_define
                .find(|character: char| !LexUtil::is_ident(character))
                .unwrap_or(after_define.len());
            let macro_name = &after_define[..macro_end];
            if macro_name.is_empty() {
                let body = Self::collapse_spaces(after_define);
                return if body.is_empty() {
                    String::from("#define")
                } else {
                    format!("#define {body}")
                };
            }
            let after_name = &after_define[macro_end..];
            if after_name.starts_with('(') {
                let body = Self::collapse_spaces(after_name);
                return format!("#define {macro_name}{body}");
            }
            let skipped = after_name.trim_start_matches([' ', '\t']);
            let body = Self::collapse_spaces(skipped);
            return if body.is_empty() {
                format!("#{directive} {macro_name}")
            } else {
                format!("#{directive} {macro_name} {body}")
            };
        }

        let has_space = tail.starts_with([' ', '\t']);
        let body = Self::collapse_spaces(tail.trim_start_matches([' ', '\t']));
        if body.is_empty() {
            format!("#{directive}")
        } else if has_space {
            format!("#{directive} {body}")
        } else {
            format!("#{directive}{body}")
        }
    }

    /// strips `//` and `/* ... */` comments from a preprocessor directive while preserving
    /// strings, character literals, `<...>` include paths, and backslash-newline continuations.
    fn strip_comments(line: &str) -> String {
        let mut output = String::with_capacity(line.len());
        let mut rest = line;
        let is_include = Self::preproc_include(line);
        let mut in_string: Option<char> = None;
        let mut in_angle = false;
        let mut escape = false;

        while let Some(character) = rest.chars().next() {
            if let Some(delimiter) = in_string {
                output.push(character);
                rest = &rest[character.len_utf8()..];
                if escape {
                    escape = false;
                } else if character == BACKSLASH {
                    escape = true;
                } else if character == delimiter {
                    in_string = None;
                }
                continue;
            }

            if is_include && in_angle {
                output.push(character);
                rest = &rest[character.len_utf8()..];
                if character == '>' {
                    in_angle = false;
                }
                continue;
            }

            if rest.starts_with("//") {
                rest = &rest[2..];
                while let Some(line_char) = rest.chars().next() {
                    if line_char == LINE_BREAK {
                        let escaped = output.ends_with(BACKSLASH);
                        if !escaped {
                            break;
                        }
                    }
                    if line_char == BACKSLASH && rest[1..].starts_with(LINE_BREAK) {
                        rest = &rest[2..];
                        continue;
                    }
                    if line_char == BACKSLASH && rest[1..].starts_with("\r\n") {
                        rest = &rest[3..];
                        continue;
                    }
                    rest = &rest[line_char.len_utf8()..];
                }
                continue;
            }

            if rest.starts_with("/*") {
                rest = &rest[2..];
                match rest.find("*/") {
                    Some(end_index) => rest = &rest[end_index + 2..],
                    None => rest = "",
                }
                output.push(' ');
                continue;
            }

            if character == CARRIAGE_RETURN {
                rest = &rest[1..];
                continue;
            }

            if character == QUOTE || character == SINGLE_QUOTE {
                in_string = Some(character);
            } else if is_include && character == '<' {
                in_angle = true;
            }

            output.push(character);
            rest = &rest[character.len_utf8()..];
        }
        output
    }

    /// checks whether `line` begins with `#include` or `#include_next`.
    fn preproc_include(line: &str) -> bool {
        let after_lead = line.trim_start_matches([' ', '\t']);
        let after_hash = match after_lead.strip_prefix(HASH) {
            Some(rest) => rest.trim_start_matches([' ', '\t']),
            None => return false,
        };
        let end_index = after_hash
            .find(|character: char| !LexUtil::is_ident(character))
            .unwrap_or(after_hash.len());
        matches!(&after_hash[..end_index], "include" | "include_next")
    }

    /// collapses horizontal whitespace inside `#include` arguments while preserving `<...>` and `"..."`.
    fn collapse_include(slice: &str) -> String {
        let mut output = String::with_capacity(slice.len());
        let mut in_quote: Option<char> = None;
        let mut escape = false;
        let mut pending_space = false;

        for character in slice.chars() {
            if let Some(delimiter) = in_quote {
                output.push(character);
                if delimiter != '>' && escape {
                    escape = false;
                } else if delimiter != '>' && character == BACKSLASH {
                    escape = true;
                } else if character == delimiter {
                    in_quote = None;
                }
                continue;
            }

            if character == '<' {
                if pending_space {
                    output.push(' ');
                    pending_space = false;
                }
                output.push(character);
                in_quote = Some('>');
                continue;
            }
            if character == QUOTE {
                if pending_space {
                    output.push(' ');
                    pending_space = false;
                }
                output.push(character);
                in_quote = Some(QUOTE);
                continue;
            }
            if character == ' ' || character == '\t' {
                pending_space = true;
                continue;
            }
            if character == LINE_BREAK {
                pending_space = false;
                output.push(character);
                continue;
            }
            if pending_space {
                output.push(' ');
                pending_space = false;
            }
            output.push(character);
        }
        output
    }

    /// collapses runs of horizontal whitespace to a single space while preserving string/char
    /// literals and backslash-newline line continuations.
    fn collapse_spaces(slice: &str) -> String {
        let mut output = String::with_capacity(slice.len());
        let mut in_quote: Option<char> = None;
        let mut escape = false;
        let mut pending_space = false;

        for character in slice.chars() {
            if let Some(delimiter) = in_quote {
                output.push(character);
                if escape {
                    escape = false;
                } else if character == BACKSLASH {
                    escape = true;
                } else if character == delimiter {
                    in_quote = None;
                }
                continue;
            }

            if character == ' ' || character == '\t' {
                pending_space = true;
                continue;
            }

            if character == LINE_BREAK {
                pending_space = false;
                output.push(character);
                continue;
            }

            if pending_space {
                output.push(' ');
                pending_space = false;
            }
            if character == QUOTE || character == SINGLE_QUOTE {
                in_quote = Some(character);
            }
            output.push(character);
        }
        output
    }

    /// recognizes prefixed string or character literals (`u8"..."`, `u'a'`, `U"..."`, `L"..."`).
    fn consume_prefixed(rest: &mut &str) -> Option<(String, bool)> {
        let (prefix_size, delimiter) = if rest.starts_with("u8\"") {
            (2, QUOTE)
        } else if rest.starts_with("u8'") {
            (2, SINGLE_QUOTE)
        } else if rest.starts_with("u\"") || rest.starts_with("U\"") || rest.starts_with("L\"") {
            (1, QUOTE)
        } else if rest.starts_with("u'") || rest.starts_with("U'") || rest.starts_with("L'") {
            (1, SINGLE_QUOTE)
        } else {
            return None;
        };

        let prefix = &rest[..prefix_size];
        *rest = &rest[prefix_size..];
        let mut literal = format!("{prefix}{}", Self::consume_literal(rest, delimiter));
        Self::attach_suffix(rest, &mut literal);
        Some((literal, delimiter == SINGLE_QUOTE))
    }

    /// appends an immediately attached C++11 user-defined literal suffix if present.
    fn attach_suffix(rest: &mut &str, literal: &mut String) {
        let next = match rest.chars().next() {
            Some(character) => character,
            None => return,
        };
        if next.is_ascii_alphabetic() || next == UNDERSCORE {
            let suffix = Self::consume_word(rest);
            literal.push_str(&suffix);
        }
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
