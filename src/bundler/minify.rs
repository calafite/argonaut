use super::lexer::LexUtil;
use super::*;
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
};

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

/// Preprocessor conditional nesting effect of a directive line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreprocCond {
    /// Opens a conditional block (`#if`, `#ifdef`, `#ifndef`).
    Open,
    /// Closes a conditional block (`#endif`).
    Close,
    /// Preserves the current conditional nesting depth.
    Other,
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
                    Self::collect_preproc(line, &mut existing);
                }
                Token::StringLiteral(_) | Token::CharLiteral(_) | Token::Punct(_) => {}
            }
        }
        (frequency, existing)
    }

    /// Extracts identifier-like tokens from a preprocessor directive line into `existing`.
    fn collect_preproc(line: &str, existing: &mut HashSet<String>) {
        let mut current = String::new();
        for ch in line.chars() {
            if LexUtil::is_ident(ch) {
                current.push(ch);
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
        let mut macro_defs = Vec::new();
        let mut counter = 0usize;

        for (word, count) in ranked {
            let mut macro_name = format!("Z{}", counter);
            while existing.contains(&macro_name) {
                counter += 1;
                macro_name = format!("Z{}", counter);
            }

            let macro_len = macro_name.len();
            let cost = 9 + macro_len + word.len();
            let old_size = word.len() * count;
            let new_size = macro_len * count;
            let savings = old_size as isize - new_size as isize - cost as isize;

            if savings > 10 {
                dictionary.insert(word.clone(), macro_name.clone());
                macro_defs.push(format!("#define {} {}", macro_name, word));
                counter += 1;
            }
        }

        (dictionary, macro_defs)
    }

    /// Reassembles minified tokens into C++ text, placing generated `#define` directives at the
    /// last top-level (conditional depth 0) preprocessor boundary before the first non-preprocessor
    /// token and inserting spaces where needed to prevent token pasting.
    fn assemble(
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
                Token::Punct(punct) => {
                    match last_punct.zip(punct.chars().next()) {
                        Some((prev, next)) if Self::punct_space(prev, next) => {
                            output.push(' ');
                        }
                        _ => {}
                    }
                    output.push_str(&punct);
                    last_alnum = false;
                    last_punct = punct.chars().last();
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

    /// Emits each generated `#define` line terminated by a newline.
    fn emit_defines(output: &mut String, macro_defs: &[String]) {
        for definition in macro_defs {
            output.push_str(definition);
            output.push(LINE_BREAK);
        }
    }

    /// Returns the index of the last top-level preprocessor directive before the first
    /// non-preprocessor token.
    fn define_pos(tokens: &[Token]) -> Option<usize> {
        let mut depth = 0usize;
        let mut insert_after = None;
        for (index, token) in tokens.iter().enumerate() {
            let line = match token {
                Token::Preproc(line) => line,
                Token::Word(_)
                | Token::Punct(_)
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

    /// Classifies the preprocessor conditional nesting effect of `line`.
    fn preproc_cond(line: &str) -> PreprocCond {
        let trimmed = Self::skip_ws(line);
        let after_hash = match trimmed.strip_prefix(HASH) {
            Some(rest) => Self::skip_ws(rest),
            None => return PreprocCond::Other,
        };
        let end = after_hash
            .find(|ch: char| !LexUtil::is_ident(ch))
            .unwrap_or(after_hash.len());
        match &after_hash[..end] {
            "if" | "ifdef" | "ifndef" => PreprocCond::Open,
            "endif" => PreprocCond::Close,
            _ => PreprocCond::Other,
        }
    }

    /// Advances `slice` past leading horizontal whitespace and single-line `/* ... */` comments.
    fn skip_ws(mut slice: &str) -> &str {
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

    /// Returns `true` if `ch` is an ASCII alphanumeric or underscore word character.
    fn is_word(ch: char) -> bool {
        LexUtil::is_ident(ch)
    }

    /// Returns `true` when emitting `next` immediately after `prev` would accidentally form a
    /// comment delimiter, digraph, or multi-character C++ operator.
    fn punct_space(prev: char, next: char) -> bool {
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
            Some(ch) => ch,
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
        let mut rest = input;
        let mut line_start = true;

        while let Some(ch) = rest.chars().next() {
            if ch == LINE_BREAK {
                line_start = true;
                rest = &rest[1..];
                continue;
            }

            if ch.is_whitespace() {
                rest = &rest[ch.len_utf8()..];
                continue;
            }

            if ch == HASH && line_start {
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

            if ch == QUOTE {
                let literal = Self::consume_literal(&mut rest, QUOTE);
                tokens.push(Token::StringLiteral(literal));
                continue;
            }

            if ch == SINGLE_QUOTE {
                let literal = Self::consume_literal(&mut rest, SINGLE_QUOTE);
                tokens.push(Token::CharLiteral(literal));
                continue;
            }

            let raw_string = if matches!(ch, 'R' | 'u' | 'U' | 'L') {
                Self::consume_raw(&mut rest)
            } else {
                None
            };
            if let Some(raw_string) = raw_string {
                tokens.push(Token::StringLiteral(raw_string));
                continue;
            }

            if ch.is_ascii_digit() {
                let number = Self::consume_number(&mut rest);
                tokens.push(Token::Word(number));
                continue;
            }

            if ch.is_alphanumeric() || ch == UNDERSCORE {
                let word = Self::consume_word(&mut rest);
                tokens.push(Token::Word(word));
                continue;
            }

            let punct = Self::consume_punct(&mut rest);
            if !punct.is_empty() {
                tokens.push(Token::Punct(punct));
            }
        }

        tokens
    }

    /// Attempts to lex a C++11 raw string literal (`R"..."`, `u8R"..."`, `uR"..."`, `UR"..."`,
    /// or `LR"..."`) from the current slice cursor.
    fn consume_raw(rest: &mut &str) -> Option<String> {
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

    /// Consumes a C++ numeric literal including C++14 `'` digit separators, fractional dots,
    /// exponent signs, and literal suffixes into a single token string.
    fn consume_number(rest: &mut &str) -> String {
        let mut pos = 0usize;
        let mut is_hex = false;
        let mut prev_char: Option<char> = None;

        while pos < rest.len() {
            let next = match rest[pos..].chars().next() {
                Some(ch) => ch,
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

    /// Consumes a maximal-munch C++ multi-character operator or single punctuation character.
    fn consume_punct(rest: &mut &str) -> String {
        for multi_op in MULTI_CHAR_OPS {
            if rest.starts_with(multi_op) {
                let matched = (*multi_op).to_string();
                *rest = &rest[multi_op.len()..];
                return matched;
            }
        }

        match rest.chars().next() {
            Some(ch) => {
                let len = ch.len_utf8();
                let punct = rest[..len].to_string();
                *rest = &rest[len..];
                punct
            }
            None => String::new(),
        }
    }

    /// Advances `rest` past the end of a `//` single-line comment.
    fn skip_line(rest: &mut &str, line_start: &mut bool) {
        match rest.find(LINE_BREAK) {
            Some(idx) => {
                *rest = &rest[idx + 1..];
                *line_start = true;
            }
            None => *rest = "",
        }
    }

    /// Advances `rest` past the closing `*/` of a block comment.
    fn skip_block(rest: &mut &str) {
        match rest.find("*/") {
            Some(idx) => *rest = &rest[idx + 2..],
            None => *rest = "",
        }
    }

    /// Consumes a preprocessor directive line including backslash-escaped line continuations.
    fn consume_macro(rest: &mut &str) -> String {
        let mut pos = 0usize;
        while pos < rest.len() {
            let ch = match rest[pos..].chars().next() {
                Some(ch) => ch,
                None => break,
            };
            pos += ch.len_utf8();
            if ch == LINE_BREAK {
                break;
            }
            if ch != BACKSLASH {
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

    /// Consumes a quoted string or character literal respecting backslash escapes.
    fn consume_literal(rest: &mut &str, delimiter: char) -> String {
        let mut pos = match rest.chars().next() {
            Some(ch) => ch.len_utf8(),
            None => return String::new(),
        };
        let mut escape = false;

        while pos < rest.len() {
            let ch = match rest[pos..].chars().next() {
                Some(ch) => ch,
                None => break,
            };
            pos += ch.len_utf8();
            if escape {
                escape = false;
            } else if ch == BACKSLASH {
                escape = true;
            } else if ch == delimiter {
                break;
            }
        }

        let literal = rest[..pos].to_string();
        *rest = &rest[pos..];
        literal
    }

    /// Consumes an identifier or keyword composed of alphanumeric and underscore characters.
    fn consume_word(rest: &mut &str) -> String {
        let end = rest
            .find(|ch: char| !(ch.is_alphanumeric() || ch == UNDERSCORE))
            .unwrap_or(rest.len());
        let word = rest[..end].to_string();
        *rest = &rest[end..];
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

    /// Verifies raw strings, digit separators, multi-char operators, and `punct_space`.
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

        assert!(Minifier::punct_space('/', '*'));
        assert!(Minifier::punct_space('/', '/'));
        assert!(Minifier::punct_space('*', '/'));
        assert!(Minifier::punct_space('+', '+'));
        assert!(Minifier::punct_space('-', '-'));
        assert!(Minifier::punct_space('<', ':'));
        assert!(Minifier::punct_space('>', '>'));
        assert!(Minifier::punct_space('.', '*'));
        assert!(!Minifier::punct_space(';', '}'));
    }

    /// Verifies generated `#define` macros appear after leading headers and before both the
    /// first code token and any mid-file conditional `#include` blocks.
    #[test]
    fn minify_places_defines_before_code_and_outside_late_conditional_includes() {
        let input = concat!(
            "#include <vector>\n",
            "#if defined(__GNUC__)\n",
            "#define FAST_ATTR 1\n",
            "#endif\n",
            "namespace custom_ns {\n",
            "int compute_weighted_total(int very_long_parameter_name) {\n",
            "    return very_long_parameter_name + very_long_parameter_name + very_long_parameter_name;\n",
            "}\n",
            "}\n",
            "#if defined(_WIN32)\n",
            "#include <io.h>\n",
            "#else\n",
            "#include <unistd.h>\n",
            "#endif\n",
            "int main() {\n",
            "    int very_long_parameter_name = 5;\n",
            "    return custom_ns::compute_weighted_total(very_long_parameter_name);\n",
            "}\n",
        );
        let minified = Minifier::minify(input);
        let include_pos = minified.find("#include <vector>").unwrap();
        let code_pos = minified.find("namespace").unwrap();
        let branch_pos = minified.find("#if defined(_WIN32)").unwrap();

        let define_matches: Vec<_> = minified.match_indices("#define Z").collect();
        assert!(!define_matches.is_empty());
        for (define_pos, _) in define_matches {
            assert!(define_pos > include_pos);
            assert!(define_pos < code_pos);
            assert!(define_pos < branch_pos);
        }
    }

    /// Verifies generated `#define` macros are emitted at depth 0 outside a leading `#ifdef`
    /// block that contains `#include` directives and code.
    #[test]
    fn minify_places_defines_outside_leading_ifdef_containing_code() {
        let input = concat!(
            "#include <iostream>\n",
            "#ifdef SOME_FLAG\n",
            "#include <vector>\n",
            "int helper_value(int very_long_identifier_name) {\n",
            "    return very_long_identifier_name + very_long_identifier_name;\n",
            "}\n",
            "#endif\n",
            "int main() {\n",
            "    int very_long_identifier_name = 7;\n",
            "    return very_long_identifier_name + very_long_identifier_name;\n",
            "}\n",
        );
        let minified = Minifier::minify(input);
        let include_pos = minified.find("#include <iostream>").unwrap();
        let ifdef_pos = minified.find("#ifdef SOME_FLAG").unwrap();
        let define_pos = minified
            .find("#define Z0 very_long_identifier_name")
            .unwrap();
        assert!(define_pos > include_pos);
        assert!(define_pos < ifdef_pos);
    }
}
