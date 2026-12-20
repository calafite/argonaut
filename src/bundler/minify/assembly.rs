// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-20

//! minifier token emission, spacing rules, and directive placement.

use super::*;

/// tracks boundary spacing state across consecutively emitted tokens.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct TokenState {
    /// whether the previously emitted token ended with an identifier or digit character.
    pub last_alnum: bool,

    /// trailing punctuation character of the previously emitted token, if any.
    pub last_punct: Option<char>,

    /// whether the previously emitted token was a string or character literal.
    pub last_literal: bool,
}

impl TokenState {
    /// resets all boundary tracking flags after emitting a line-oriented directive.
    pub(super) fn reset(&mut self) {
        self.last_alnum = false;
        self.last_punct = None;
        self.last_literal = false;
    }
}

impl Minifier {
    /// reassembles minified tokens, places generated macros outside conditional regions, and
    /// inserts spaces where adjacent tokens would otherwise combine into a different token.
    pub(super) fn assemble(
        tokens: Vec<Token>,
        dictionary: &HashMap<String, String>,
        macro_defs: &[String],
        options: &MinifyOptions,
    ) -> String {
        let mut output = String::new();
        if options.level == MinifyLevel::Standard {
            output.push_str("// argo\n");
        }

        let cpp11_plus = options.std_version >= 11;
        let insert_after = Self::define_pos(&tokens);
        if insert_after.is_none() {
            Self::emit_defines(&mut output, macro_defs);
        }

        let mut state = TokenState::default();
        for (index, token) in tokens.into_iter().enumerate() {
            match token {
                Token::Preproc(preproc_line) => {
                    if !output.ends_with(LINE_BREAK) && !output.is_empty() {
                        output.push(LINE_BREAK);
                    }
                    let compacted = Self::compact_preproc(&preproc_line);
                    output.push_str(&compacted);
                    if !compacted.ends_with(LINE_BREAK) {
                        output.push(LINE_BREAK);
                    }
                    state.reset();
                }
                Token::StringLiteral(literal) | Token::CharLiteral(literal) => {
                    Self::emit_literal(&mut output, &literal, &mut state);
                }
                Token::Punctuation(punctuation) => {
                    Self::emit_punct(&mut output, &punctuation, &mut state, cpp11_plus);
                }
                Token::Word(word) => {
                    let mapped = dictionary.get(&word).unwrap_or(&word);
                    Self::emit_word(&mut output, mapped, &mut state);
                }
            }

            if insert_after == Some(index) {
                Self::emit_defines(&mut output, macro_defs);
                state.reset();
            }
        }
        output
    }

    /// renders a slice of non-preprocessor tokens using the same spacing rules as `assemble`.
    pub(super) fn render_slice(tokens: &[Token], cpp11_plus: bool) -> String {
        let mut output = String::new();
        let mut state = TokenState::default();
        for token in tokens {
            match token {
                Token::Preproc(preproc_line) => {
                    if !output.ends_with(LINE_BREAK) && !output.is_empty() {
                        output.push(LINE_BREAK);
                    }
                    output.push_str(&Self::compact_preproc(preproc_line));
                    output.push(LINE_BREAK);
                    state.reset();
                }
                Token::StringLiteral(literal) | Token::CharLiteral(literal) => {
                    Self::emit_literal(&mut output, literal, &mut state);
                }
                Token::Punctuation(punctuation) => {
                    Self::emit_punct(&mut output, punctuation, &mut state, cpp11_plus);
                }
                Token::Word(word) => {
                    Self::emit_word(&mut output, word, &mut state);
                }
            }
        }
        output
    }

    /// computes whether inserting `next` directly after `prev` requires an intervening space.
    pub(super) fn needs_gap(prev: &Token, next: &Token, cpp11_plus: bool) -> bool {
        let mut state = TokenState::default();
        match prev {
            Token::Preproc(_) => return false,
            Token::StringLiteral(literal) | Token::CharLiteral(literal) => {
                state.last_alnum = literal.chars().last().is_some_and(Self::is_word);
                state.last_literal = true;
            }
            Token::Punctuation(punctuation) => {
                state.last_punct = punctuation.chars().last();
            }
            Token::Word(word) => {
                state.last_alnum = word.chars().last().is_some_and(Self::is_word);
            }
        }

        match next {
            Token::Preproc(_) => false,
            Token::StringLiteral(literal) | Token::CharLiteral(literal) => {
                let starts_alnum = literal.chars().next().is_some_and(Self::is_word);
                state.last_alnum && starts_alnum
            }
            Token::Punctuation(punctuation) => match state
                .last_punct
                .zip(punctuation.chars().next())
            {
                Some((prev_char, next_char)) => Self::punct_space(prev_char, next_char, cpp11_plus),
                None => false,
            },
            Token::Word(word) => {
                let starts_alnum = word.chars().next().is_some_and(Self::is_word);
                (state.last_alnum || state.last_literal) && starts_alnum
            }
        }
    }

    /// appends a string or character literal token with boundary spacing as required.
    fn emit_literal(output: &mut String, literal: &str, state: &mut TokenState) {
        let starts_alnum = literal.chars().next().is_some_and(Self::is_word);
        if state.last_alnum && starts_alnum {
            output.push(' ');
        }
        output.push_str(literal);
        state.last_alnum = literal.chars().last().is_some_and(Self::is_word);
        state.last_punct = None;
        state.last_literal = true;
    }

    /// appends a punctuation or operator token with boundary spacing as required.
    fn emit_punct(
        output: &mut String,
        punctuation: &str,
        state: &mut TokenState,
        cpp11_plus: bool,
    ) {
        match state.last_punct.zip(punctuation.chars().next()) {
            Some((prev, next)) if Self::punct_space(prev, next, cpp11_plus) => {
                output.push(' ');
            }
            _ => {}
        }
        output.push_str(punctuation);
        state.last_alnum = false;
        state.last_punct = punctuation.chars().last();
        state.last_literal = false;
    }

    /// appends a word or numeric token with boundary spacing as required.
    fn emit_word(output: &mut String, word: &str, state: &mut TokenState) {
        let starts_alnum = word.chars().next().is_some_and(Self::is_word);
        if (state.last_alnum || state.last_literal) && starts_alnum {
            output.push(' ');
        }
        output.push_str(word);
        state.last_alnum = word.chars().last().is_some_and(Self::is_word);
        state.last_punct = None;
        state.last_literal = false;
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

    /// classifies the preprocessor conditional nesting effect of `line`.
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

    /// returns true when emitting `next` immediately after `prev` would accidentally form a
    /// comment delimiter, digraph, or multi-character C++ operator.
    pub(super) fn punct_space(prev: char, next: char, cpp11_plus: bool) -> bool {
        if prev == '>' && next == '>' {
            return !cpp11_plus;
        }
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
}
