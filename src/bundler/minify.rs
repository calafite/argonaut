// author: Walter Linhares
// created: 2026-07-04
// modified: 2026-12-19

use super::lexer::LexUtil;

mod assembly;
mod lexer;

use super::*;
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
};

/// lexical token produced while scanning C++ source in minifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    /// a preprocessor directive line.
    Preproc(String),

    /// double-quoted or raw string literal.
    StringLiteral(String),

    /// single-quoted character literal.
    CharLiteral(String),

    /// identifier, keyword, or numeric literal.
    Word(String),

    /// single- or multi-character punctuation or operator token.
    Punctuation(String),
}

/// preprocessor conditional nesting effect of a directive line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreprocCond {
    /// opens a conditional block.
    Open,

    /// closes a conditional block.
    Close,

    /// preserves the current conditional nesting depth.
    Other,
}

/// C++ keywords, primitive types, alternative operators, program entry identifiers, standard library
/// identifiers, and directive names that must not be replaced by generated macros.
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

/// multi-character C++ operators ordered longest-first for maximal-munch lexing.
const MULTI_CHAR_OPS: &[&str] = &[
    "<<=", ">>=", "->*", "...", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "++", "--", "->",
    "::", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", ".*", "##",
];

/// compresses bundled C++ source code by stripping whitespace/comments and aliasing frequent
/// identifiers via generated numbered macros.
pub struct Minifier;
impl Minifier {
    /// minifies input C++ source and returns the compressed source text.
    pub fn minify(input: &str) -> String {
        let tokens = Self::lex_cpp(input);

        let (frequency, existing) = Self::analyse(&tokens);

        let (dictionary, definitions) = Self::optimise(frequency, &existing);
        Self::assemble(tokens, &dictionary, &definitions)
    }

    /// counts replaceable identifier frequencies and records all existing identifiers, including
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
                Token::StringLiteral(_) | Token::CharLiteral(_) | Token::Punctuation(_) => {}
            }
        }
        (frequency, existing)
    }

    /// collects identifier-like words from a preprocessor directive to avoid macro name collisions.
    fn collect_preproc(line: &str, existing: &mut HashSet<String>) {
        let mut current = String::new();
        for character in line.chars() {
            if LexUtil::is_ident(character) {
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

    /// selects identifiers whose macro substitution yields net byte savings and builds
    /// macro definitions without colliding with names already present.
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

    /// ranks candidate identifiers by their total byte contribution.
    fn rank_tokens((word, count): &(String, usize)) -> Reverse<usize> {
        Reverse(word.len() * *count)
    }
}

#[cfg(test)]
/// unit tests for minification.
mod tests {

    use super::*;

    /// verifies language keywords, the program entry point, and standard library names are never replaced.
    #[test]
    fn reserved_keywords() {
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

    /// verifies directive identifiers reserve names for generated macros.
    #[test]
    fn macro_collisions() {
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

    /// verifies literal preservation and spacing between adjacent operators.
    #[test]
    fn literal_spacing() {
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

    /// verifies generated macro definitions follow leading headers and precede source code and
    /// later conditional includes.
    #[test]
    fn define_placement() {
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

    /// verifies generated macro definitions are placed outside a leading conditional region
    /// containing headers and source code.
    #[test]
    fn ifdef_placement() {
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
