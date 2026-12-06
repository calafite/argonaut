use super::*;
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
};

/// Maximum delimiter length permitted in a C++11 raw string literal.
const MAX_RAW_STRING_DELIM: usize = 16;

/// Lexical token produced while scanning C++ source in [`Minifier`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    /// Preprocessor directive line beginning with `#`.
    Preproc(String),
    /// Double-quoted or raw string literal.
    StringLiteral(String),
    /// Single-quoted character literal.
    CharLiteral(String),
    /// Identifier, keyword, or numeric literal.
    Word(String),
    /// Single- or multi-character punctuation or operator token.
    Punct(String),
}

/// C++ keywords, primitive types, alternative operator tokens, `main`, `std`, and
/// preprocessor directive names that must never be replaced by generated macros.
const RESERVED_KEYWORDS: &[&str] = &[
    "alignas",
    "alignof",
    "and",
    "and_eq",
    "asm",
    "auto",
    "bitand",
    "bitor",
    "bool",
    "break",
    "case",
    "catch",
    "char",
    "char8_t",
    "char16_t",
    "char32_t",
    "class",
    "co_await",
    "co_return",
    "co_yield",
    "compl",
    "concept",
    "const",
    "const_cast",
    "consteval",
    "constexpr",
    "constinit",
    "continue",
    "decltype",
    "default",
    "define",
    "defined",
    "delete",
    "do",
    "double",
    "dynamic_cast",
    "elif",
    "else",
    "endif",
    "enum",
    "error",
    "explicit",
    "export",
    "extern",
    "false",
    "final",
    "float",
    "for",
    "friend",
    "goto",
    "if",
    "ifdef",
    "ifndef",
    "include",
    "inline",
    "int",
    "line",
    "long",
    "main",
    "mutable",
    "namespace",
    "new",
    "noexcept",
    "not",
    "not_eq",
    "nullptr",
    "operator",
    "or",
    "or_eq",
    "override",
    "pragma",
    "private",
    "protected",
    "public",
    "register",
    "reinterpret_cast",
    "requires",
    "return",
    "short",
    "signed",
    "sizeof",
    "static",
    "static_assert",
    "static_cast",
    "std",
    "struct",
    "switch",
    "template",
    "this",
    "thread_local",
    "throw",
    "true",
    "try",
    "typedef",
    "typeid",
    "typename",
    "undef",
    "union",
    "unsigned",
    "using",
    "virtual",
    "void",
    "volatile",
    "warning",
    "wchar_t",
    "while",
    "xor",
    "xor_eq",
];

/// Multi-character C++ operators ordered longest-first for maximal-munch lexing.
const MULTI_CHAR_OPS: &[&str] = &[
    "<<=", ">>=", "->*", "...", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "++", "--", "->",
    "::", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", ".*", "##",
];

/// Compresses bundled C++ source code by stripping whitespace/comments and aliasing frequent
/// identifiers via generated `#define Z<N>` macros.
pub struct Minifier;

impl Minifier {
    /// Minifies `input` C++ source and returns the compressed source text.
    pub fn minify(input: &str) -> String {
        let tokens = Self::lex_cpp(input);
        let (frequency, existing) = Self::analyse(&tokens);
        let (dictionary, definitions) = Self::optimise(frequency, &existing);
        Self::assemble(tokens, &dictionary, &definitions)
    }

    /// Counts replaceable identifier frequencies and records all existing identifiers, including
    /// symbols inside preprocessor directives, so generated macros cannot collide.
    fn analyse(tokens: &[Token]) -> (HashMap<String, usize>, HashSet<String>) {
        let mut frequency = HashMap::new();
        let mut existing = HashSet::new();
        for token in tokens {
            match token {
                Token::Word(word) => {
                    existing.insert(word.clone());
                    if Self::safe_macro(word) && word.len() >= 4 {
                        *frequency.entry(word.clone()).or_insert(0) += 1;
                    }
                }
                Token::Preproc(line) => {
                    Self::collect_preproc_identifiers(line, &mut existing);
                }
                Token::StringLiteral(_) | Token::CharLiteral(_) | Token::Punct(_) => {}
            }
        }
        (frequency, existing)
    }

    /// Extracts identifier-like tokens from a preprocessor directive line into `existing`.
    fn collect_preproc_identifiers(line: &str, existing: &mut HashSet<String>) {
        let mut current = String::new();
        for character in line.chars() {
            if character.is_ascii_alphanumeric() || character == UNDERSCORE {
                current.push(character);
            } else if !current.is_empty() {
                existing.insert(current.clone());
                current.clear();
            }
        }
        if !current.is_empty() {
            existing.insert(current);
        }
    }

    /// Selects identifiers whose macro substitution yields net byte savings and builds
    /// `#define Z<N>` definitions without colliding with `existing` names.
    fn optimise(
        frequency: HashMap<String, usize>,
        existing: &HashSet<String>,
    ) -> (HashMap<String, String>, Vec<String>) {
        let mut ranked: Vec<_> = frequency.into_iter().collect();
        ranked.sort_by_key(Self::rank_tokens);

        let mut dictionary = HashMap::new();
        let mut macro_definitions = Vec::new();
        let mut macro_counter = 0;

        for (word, count) in ranked {
            let mut macro_name = format!("Z{}", macro_counter);
            while existing.contains(&macro_name) {
                macro_counter += 1;
                macro_name = format!("Z{}", macro_counter);
            }

            let macro_len = macro_name.len();
            let cost = 9 + macro_len + word.len();
            let old_size = word.len() * count;
            let new_size = macro_len * count;

            let savings = old_size as isize - new_size as isize - cost as isize;

            if savings > 10 {
                dictionary.insert(word.clone(), macro_name.clone());
                macro_definitions.push(format!("#define {} {}", macro_name, word));
                macro_counter += 1;
            }
        }

        (dictionary, macro_definitions)
    }

    /// Reassembles minified tokens into C++ text, placing generated `#define` directives after
    /// the last `#include` and inserting spaces where needed to prevent token pasting.
    fn assemble(
        tokens: Vec<Token>,
        dictionary: &HashMap<String, String>,
        macro_defs: &[String],
    ) -> String {
        let mut output = String::new();
        output.push_str("// COMPRESSED BY ARGONAUT\n");

        let last_include_idx = tokens.iter().rposition(Self::is_include_directive);
        if last_include_idx.is_none() {
            Self::emit_macro_defs(&mut output, macro_defs);
        }

        let mut last_alnum = false;
        let mut last_punct_char: Option<char> = None;

        for (index, token) in tokens.into_iter().enumerate() {
            match token {
                Token::Preproc(preprocessor_string) => {
                    if !output.ends_with(LINE_BREAK) && !output.is_empty() {
                        output.push(LINE_BREAK);
                    }
                    output.push_str(&preprocessor_string);
                    if !preprocessor_string.ends_with(LINE_BREAK) {
                        output.push(LINE_BREAK);
                    }
                    last_alnum = false;
                    last_punct_char = None;
                }
                Token::StringLiteral(literal) | Token::CharLiteral(literal) => {
                    let starts_alnum = literal.chars().next().is_some_and(Self::is_word_char);
                    if last_alnum && starts_alnum {
                        output.push(' ');
                    }
                    output.push_str(&literal);
                    last_alnum = false;
                    last_punct_char = None;
                }
                Token::Punct(punctuation) => {
                    match last_punct_char.zip(punctuation.chars().next()) {
                        Some((prev, next)) if Self::needs_punct_space(prev, next) => {
                            output.push(' ');
                        }
                        _ => {}
                    }
                    output.push_str(&punctuation);
                    last_alnum = false;
                    last_punct_char = punctuation.chars().last();
                }
                Token::Word(word) => {
                    let mapped = dictionary.get(&word).unwrap_or(&word);
                    let starts_alnum = mapped.chars().next().is_some_and(Self::is_word_char);

                    if last_alnum && starts_alnum {
                        output.push(' ');
                    }

                    output.push_str(mapped);
                    last_alnum = mapped.chars().last().is_some_and(Self::is_word_char);
                    last_punct_char = None;
                }
            }

            if last_include_idx == Some(index) {
                Self::emit_macro_defs(&mut output, macro_defs);
                last_alnum = false;
                last_punct_char = None;
            }
        }
        output
    }

    /// Emits each generated `#define` line terminated by a newline.
    fn emit_macro_defs(output: &mut String, macro_defs: &[String]) {
        for definition in macro_defs {
            output.push_str(definition);
            output.push(LINE_BREAK);
        }
    }

    /// Returns `true` when `token` is a `#include` preprocessor directive.
    fn is_include_directive(token: &Token) -> bool {
        let line = match token {
            Token::Preproc(line) => line,
            _ => return false,
        };
        let trimmed = line.trim_start();
        let after_hash = match trimmed.strip_prefix(HASH) {
            Some(rest) => rest.trim_start(),
            None => return false,
        };
        let after_kw = match after_hash.strip_prefix("include") {
            Some(rest) => rest,
            None => return false,
        };
        matches!(
            after_kw.chars().next(),
            Some(character) if character.is_whitespace() || character == QUOTE || character == '<'
        )
    }

    /// Returns `true` if `character` is an ASCII alphanumeric or underscore word character.
    fn is_word_char(character: char) -> bool {
        character.is_ascii_alphanumeric() || character == UNDERSCORE
    }

    /// Returns `true` when emitting `next` immediately after `prev` would accidentally form a
    /// comment delimiter, digraph, or multi-character C++ operator.
    fn needs_punct_space(prev: char, next: char) -> bool {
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

    /// Returns `true` if `word` is an identifier eligible for macro aliasing.
    fn safe_macro(word: &str) -> bool {
        let first = match word.chars().next() {
            Some(character) => character,
            None => return false,
        };
        if first.is_ascii_digit() || word.starts_with(DOUBLE_UNDERSCORE) {
            return false;
        }
        !RESERVED_KEYWORDS.contains(&word)
    }

    /// Lexes C++ source text into a sequence of [`Token`] values, stripping comments.
    fn lex_cpp(input: &str) -> Vec<Token> {
        let mut tokens = Vec::new();
        let mut chars = input.chars().peekable();
        let mut line_start = true;

        while let Some(&character) = chars.peek() {
            if character == LINE_BREAK {
                line_start = true;
                chars.next();
                continue;
            }

            if character.is_whitespace() {
                chars.next();
                continue;
            }

            if character == HASH && line_start {
                let macro_string = Self::consume_macro(&mut chars);
                tokens.push(Token::Preproc(macro_string));
                line_start = true;
                continue;
            }

            line_start = false;

            if character == SLASH {
                let mut look = chars.clone();
                look.next();
                if let Some(&nc) = look.peek() {
                    if nc == SLASH {
                        chars.next();
                        chars.next();
                        Self::skip_comment(&mut chars, &mut line_start);
                        continue;
                    } else if nc == STAR {
                        chars.next();
                        chars.next();
                        Self::skip_block(&mut chars);
                        continue;
                    }
                }
            }

            if character == QUOTE {
                let string = Self::consume_literal(&mut chars, QUOTE);
                tokens.push(Token::StringLiteral(string));
                continue;
            }

            if character == SINGLE_QUOTE {
                let string = Self::consume_literal(&mut chars, SINGLE_QUOTE);
                tokens.push(Token::CharLiteral(string));
                continue;
            }

            let raw_string = if matches!(character, 'R' | 'u' | 'U' | 'L') {
                Self::try_consume_raw_string(&mut chars)
            } else {
                None
            };
            if let Some(raw_string) = raw_string {
                tokens.push(Token::StringLiteral(raw_string));
                continue;
            }

            if character.is_ascii_digit() {
                let number = Self::consume_number(&mut chars);
                tokens.push(Token::Word(number));
                continue;
            }

            if character.is_alphanumeric() || character == UNDERSCORE {
                let word = Self::consume_word(&mut chars);
                tokens.push(Token::Word(word));
                continue;
            }

            let punct = Self::consume_punct(&mut chars);
            if !punct.is_empty() {
                tokens.push(Token::Punct(punct));
            }
        }

        tokens
    }

    /// Attempts to lex a C++11 raw string literal (`R"..."`, `u8R"..."`, `uR"..."`, `UR"..."`,
    /// or `LR"..."`) from the current cursor position.
    fn try_consume_raw_string(
        chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    ) -> Option<String> {
        let mut look = chars.clone();
        let mut raw = String::new();

        let first = look.next()?;
        raw.push(first);

        match first {
            'R' => {
                if look.next()? != QUOTE {
                    return None;
                }
                raw.push(QUOTE);
            }
            'u' => {
                let second = look.next()?;
                raw.push(second);
                if second == '8' {
                    if look.next()? != 'R' {
                        return None;
                    }
                    raw.push('R');
                } else if second != 'R' {
                    return None;
                }
                if look.next()? != QUOTE {
                    return None;
                }
                raw.push(QUOTE);
            }
            'U' | 'L' => {
                if look.next()? != 'R' {
                    return None;
                }
                raw.push('R');
                if look.next()? != QUOTE {
                    return None;
                }
                raw.push(QUOTE);
            }
            _ => return None,
        }

        let mut delimiter = String::new();
        let mut found_open_paren = false;
        for ch in look.by_ref() {
            raw.push(ch);
            if ch == '(' {
                found_open_paren = true;
                break;
            }
            let invalid_delim = ch.is_whitespace() || matches!(ch, ')' | '\\');
            if invalid_delim || delimiter.chars().count() >= MAX_RAW_STRING_DELIM {
                return None;
            }
            delimiter.push(ch);
        }

        if !found_open_paren {
            return None;
        }

        let closing_seq = format!("){delimiter}\"");
        for ch in look.by_ref() {
            raw.push(ch);
            if raw.ends_with(&closing_seq) {
                break;
            }
        }

        *chars = look;
        Some(raw)
    }

    /// Consumes a C++ numeric literal including C++14 `'` digit separators, fractional dots,
    /// exponent signs, and literal suffixes into a single token string.
    fn consume_number(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
        let mut number = String::new();
        let mut is_hex = false;

        while let Some(&next) = chars.peek() {
            let last = number.chars().last();
            if number.len() == 1 && last == Some('0') && matches!(next, 'x' | 'X') {
                is_hex = true;
            }

            let is_exponent_sign = (next == '+' || next == '-')
                && if is_hex {
                    matches!(last, Some('p' | 'P'))
                } else {
                    matches!(last, Some('e' | 'E'))
                };

            let is_dot = if next == '.' {
                let mut look = chars.clone();
                look.next();
                look.peek() != Some(&'.')
            } else {
                false
            };

            if next.is_ascii_alphanumeric()
                || next == UNDERSCORE
                || next == SINGLE_QUOTE
                || is_dot
                || is_exponent_sign
            {
                if let Some(ch) = chars.next() {
                    number.push(ch);
                }
            } else {
                break;
            }
        }

        number
    }

    /// Consumes a maximal-munch C++ multi-character operator or single punctuation character.
    fn consume_punct(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
        let mut look = chars.clone();
        let mut candidate = String::new();
        for _ in 0..3 {
            match look.next() {
                Some(ch) => candidate.push(ch),
                None => break,
            }
        }

        for op in MULTI_CHAR_OPS {
            if candidate.starts_with(op) {
                let mut matched = String::with_capacity(op.len());
                for _ in op.chars() {
                    if let Some(ch) = chars.next() {
                        matched.push(ch);
                    }
                }
                return matched;
            }
        }

        match chars.next() {
            Some(ch) => ch.to_string(),
            None => String::new(),
        }
    }

    /// Advances `chars` past the end of a `//` single-line comment.
    fn skip_comment(chars: &mut std::iter::Peekable<std::str::Chars>, line_start: &mut bool) {
        for character in chars.by_ref() {
            if character == '\n' {
                *line_start = true;
                break;
            }
        }
    }

    /// Advances `chars` past the closing `*/` of a block comment.
    fn skip_block(chars: &mut std::iter::Peekable<std::str::Chars>) {
        let mut was_star = false;
        for character in chars.by_ref() {
            if was_star && character == SLASH {
                break;
            }
            was_star = character == STAR;
        }
    }

    /// Consumes a preprocessor directive line including backslash-escaped line continuations.
    fn consume_macro(chars: &mut std::iter::Peekable<std::str::Chars>) -> String {
        let mut preprocessor_string = String::new();

        loop {
            let next = chars.next();
            let macro_character = match next {
                Some(character) => character,
                None => break,
            };
            preprocessor_string.push(macro_character);
            if macro_character == LINE_BREAK {
                break;
            }
            if macro_character != BACKSLASH {
                continue;
            }
            let peeked = chars.peek();
            let next_character = match peeked {
                Some(character) => *character,
                None => continue,
            };
            let lb = next_character == LINE_BREAK;
            let cr = next_character == CARRIAGE_RETURN;
            let continuation = lb || cr;
            if !continuation {
                continue;
            }
            let continued = match chars.next() {
                Some(character) => character,
                None => break,
            };
            preprocessor_string.push(continued);
            let cr_end = preprocessor_string.ends_with(CARRIAGE_RETURN);
            if !cr_end {
                continue;
            }
            let next_lf = chars.peek() == Some(&LINE_BREAK);
            if !next_lf {
                continue;
            }
            let lf = match chars.next() {
                Some(character) => character,
                None => break,
            };
            preprocessor_string.push(lf);
        }
        preprocessor_string
    }

    /// Consumes a quoted string or character literal respecting backslash escapes.
    fn consume_literal(
        chars: &mut std::iter::Peekable<std::str::Chars>,
        delimiter: char,
    ) -> String {
        let mut string = String::new();
        let next_character = chars.next();
        if let Some(next_character) = next_character {
            string.push(next_character);
            let mut escape = false;
            for character in chars.by_ref() {
                string.push(character);
                if escape {
                    escape = false;
                } else if character == BACKSLASH {
                    escape = true;
                } else if character == delimiter {
                    break;
                }
            }
        }
        string
    }

    /// Consumes an identifier or keyword composed of alphanumeric and underscore characters.
    fn consume_word(chars: &mut std::iter::Peekable<std::str::Chars>) -> String {
        let mut word = String::new();
        while let Some(&word_character) = chars.peek() {
            if word_character.is_alphanumeric() || word_character == UNDERSCORE {
                let next_char = chars.next();
                if let Some(next_char) = next_char {
                    word.push(next_char);
                }
            } else {
                break;
            }
        }
        word
    }

    /// Orders candidate identifiers by descending total byte footprint (`length * count`).
    fn rank_tokens((word, count): &(String, usize)) -> Reverse<usize> {
        Reverse(word.len() * *count)
    }
}

#[cfg(test)]
/// Unit tests for [`Minifier`].
mod tests {
    use super::*;

    /// Verifies reserved C++ keywords and `main`/`std` are never replaced by macros.
    #[test]
    fn minify_preserves_reserved_keywords_and_places_defines_after_includes() {
        let input = concat!(
            "#include <iostream>\n",
            "#include <vector>\n",
            "constexpr int very_long_constant_name = 42;\n",
            "int main() {\n",
            "    int s = very_long_constant_name + very_long_constant_name + very_long_constant_name;\n",
            "    std::cout << s << very_long_constant_name;\n",
            "    return 0;\n",
            "}\n",
        );
        let minified = Minifier::minify(input);
        let include_pos = minified.rfind("#include <vector>").unwrap();
        let define_pos = minified.find("#define Z0 very_long_constant_name").unwrap();
        assert!(define_pos > include_pos);
        assert!(minified.contains("constexpr int Z0=42;"));
        assert!(minified.contains("int main()"));
        assert!(minified.contains("std::cout<<s<<Z0;"));
    }

    /// Verifies identifiers appearing inside `#ifdef`/`#define` lines prevent `Z<N>` collisions.
    #[test]
    fn minify_avoids_preprocessor_identifier_collisions() {
        let input = concat!(
            "#ifdef Z0\n",
            "#define Z1 1\n",
            "#endif\n",
            "int very_long_identifier_value = 0;\n",
            "int f() { return very_long_identifier_value + very_long_identifier_value + very_long_identifier_value + very_long_identifier_value; }\n",
        );
        let minified = Minifier::minify(input);
        assert!(!minified.contains("#define Z0 very_long_identifier_value"));
        assert!(!minified.contains("#define Z1 very_long_identifier_value"));
        assert!(minified.contains("#define Z2 very_long_identifier_value"));
    }

    /// Verifies raw strings, digit separators, multi-char operators, and `needs_punct_space`.
    #[test]
    fn minify_preserves_raw_strings_numbers_operators_and_punct_spacing() {
        let input = concat!(
            "const char* fn() { return R\"tag(// kept /* too */)tag\"; }\n",
            "long long n = 1'000'000 + 0xFF'AA;\n",
            "int g(int* p) { int a = 1; a /= 2; return a / *p + a + +a - -a; }\n",
            "template <class T> void h() {}\n",
            "void k() { h< ::std::string>(); }\n",
        );
        let minified = Minifier::minify(input);
        assert!(minified.contains("return R\"tag(// kept /* too */)tag\""));
        assert!(minified.contains("1'000'000+0xFF'AA"));
        assert!(minified.contains("a/=2;"));
        assert!(minified.contains("a/ *p"));
        assert!(minified.contains("a+ +a"));
        assert!(minified.contains("a- -a"));
        assert!(minified.contains("h< ::std::string>()"));

        assert!(Minifier::needs_punct_space('/', '*'));
        assert!(Minifier::needs_punct_space('/', '/'));
        assert!(Minifier::needs_punct_space('*', '/'));
        assert!(Minifier::needs_punct_space('+', '+'));
        assert!(Minifier::needs_punct_space('-', '-'));
        assert!(Minifier::needs_punct_space('<', ':'));
        assert!(Minifier::needs_punct_space('>', '>'));
        assert!(Minifier::needs_punct_space('.', '*'));
        assert!(!Minifier::needs_punct_space(';', '}'));
    }
}
