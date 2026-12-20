// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19

//! minifier token emission and directive placement.

use super::*;

impl Minifier {
    /// reassembles minified tokens, places generated macros outside conditional regions, and
    /// inserts spaces where adjacent tokens would otherwise combine into a different token.
    pub(super) fn assemble(
        tokens: Vec<Token>,
        dictionary: &HashMap<String, String>,
        macro_defs: &[String],
    ) -> String {
        let mut output = String::new();
        output.push_str("// COMPRESSED BY ARGONAUT\n");

        let insert_after = Self::define_pos(&tokens);
        if insert_after.is_none() {
            Self::emit_defines(&mut output, macro_defs);
        }

        let mut last_alnum = false;

        let mut last_punct: Option<char> = None;
        for (index, token) in tokens.into_iter().enumerate() {
            match token {
                Token::Preproc(preproc_line) => {
                    if !output.ends_with(LINE_BREAK) && !output.is_empty() {
                        output.push(LINE_BREAK);
                    }

                    output.push_str(&preproc_line);
                    if !preproc_line.ends_with(LINE_BREAK) {
                        output.push(LINE_BREAK);
                    }
                    last_alnum = false;
                    last_punct = None;
                }
                Token::StringLiteral(literal) | Token::CharLiteral(literal) => {
                    let starts_alnum = literal.chars().next().is_some_and(Self::is_word);
                    if last_alnum && starts_alnum {
                        output.push(' ');
                    }

                    output.push_str(&literal);
                    last_alnum = false;
                    last_punct = None;
                }
                Token::Punctuation(punctuation) => {
                    match last_punct.zip(punctuation.chars().next()) {
                        Some((prev, next)) if Self::punct_space(prev, next) => {
                            output.push(' ');
                        }
                        _ => {}
                    }

                    output.push_str(&punctuation);
                    last_alnum = false;
                    last_punct = punctuation.chars().last();
                }
                Token::Word(word) => {
                    let mapped = dictionary.get(&word).unwrap_or(&word);

                    let starts_alnum = mapped.chars().next().is_some_and(Self::is_word);
                    if last_alnum && starts_alnum {
                        output.push(' ');
                    }

                    output.push_str(mapped);
                    last_alnum = mapped.chars().last().is_some_and(Self::is_word);
                    last_punct = None;
                }
            }

            if insert_after == Some(index) {
                Self::emit_defines(&mut output, macro_defs);
                last_alnum = false;
                last_punct = None;
            }
        }
        output
    }

    /// emits each generated macro definition followed by a newline.
    pub(super) fn emit_defines(output: &mut String, macro_defs: &[String]) {
        for definition in macro_defs {
            output.push_str(definition);
            output.push(LINE_BREAK);
        }
    }

    /// returns the index of the last top-level preprocessor directive before the first
    /// non-preprocessor token.
    pub(super) fn define_pos(tokens: &[Token]) -> Option<usize> {
        let mut depth = 0usize;

        let mut insert_after = None;
        for (index, token) in tokens.iter().enumerate() {
            let line = match token {
                Token::Preproc(line) => line,
                Token::Word(_)
                | Token::Punctuation(_)
                | Token::StringLiteral(_)
                | Token::CharLiteral(_) => break,
            };
            match Self::preproc_cond(line) {
                PreprocCond::Open => depth += 1,
                PreprocCond::Close => depth = depth.saturating_sub(1),
                PreprocCond::Other => {}
            }

            if depth == 0 {
                insert_after = Some(index);
            }
        }
        insert_after
    }

    /// classifies the preprocessor conditional nesting effect of line.
    pub(super) fn preproc_cond(line: &str) -> PreprocCond {
        let trimmed = Self::skip_ws(line);

        let after_hash = match trimmed.strip_prefix(HASH) {
            Some(rest) => Self::skip_ws(rest),
            None => return PreprocCond::Other,
        };

        let end = after_hash
            .find(|character: char| !LexUtil::is_ident(character))
            .unwrap_or(after_hash.len());
        match &after_hash[..end] {
            "if" | "ifdef" | "ifndef" => PreprocCond::Open,
            "endif" => PreprocCond::Close,
            _ => PreprocCond::Other,
        }
    }

    /// skips leading horizontal whitespace and single-line block comments.
    pub(super) fn skip_ws(mut slice: &str) -> &str {
        loop {
            slice = slice.trim_start_matches([' ', '\t']);

            let after_open = match slice.strip_prefix("/*") {
                Some(rest) => rest,
                None => return slice,
            };
            match after_open.find("*/") {
                Some(end) => slice = &after_open[end + 2..],
                None => return "",
            }
        }
    }

    /// identifies ASCII letters, digits, and underscores used in words.
    pub(super) fn is_word(character: char) -> bool {
        LexUtil::is_ident(character)
    }

    /// returns true when emitting next immediately after prev would accidentally form a
    /// comment delimiter, digraph, or multi-character C++ operator.
    pub(super) fn punct_space(prev: char, next: char) -> bool {
        matches!(
            (prev, next),
            ('/', '*')
                | ('/', '/')
                | ('*', '/')
                | ('+', '+')
                | ('-', '-')
                | ('+', '=')
                | ('-', '=')
                | ('-', '>')
                | ('<', '<')
                | ('<', '=')
                | ('<', ':')
                | ('<', '%')
                | ('>', '>')
                | ('>', '=')
                | (':', ':')
                | (':', '>')
                | ('=', '=')
                | ('&', '&')
                | ('&', '=')
                | ('|', '|')
                | ('|', '=')
                | ('!', '=')
                | ('*', '=')
                | ('%', '=')
                | ('^', '=')
                | ('/', '=')
                | ('%', '>')
                | ('%', ':')
                | ('#', '#')
                | ('.', '.')
                | ('.', '*')
        )
    }

    /// identifies names eligible for macro aliasing.
    pub(super) fn safe_macro(word: &str) -> bool {
        let first = match word.chars().next() {
            Some(character) => character,
            None => return false,
        };
        if first.is_ascii_digit() || word.starts_with(DOUBLE_UNDERSCORE) {
            return false;
        }
        !RESERVED_KEYWORDS.contains(&word)
    }
}
