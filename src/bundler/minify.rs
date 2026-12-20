// author: Walter Linhares
// created: 2026-07-04
// modified: 2026-12-20

use self::alpha::AlphaRenamer;
use self::dictionary::{DictionaryBuilder, MacroPool};
use self::phrase::PhraseCompactor;
use super::lexer::LexUtil;
use super::*;
use std::collections::{HashMap, HashSet};

mod alpha;
mod assembly;
mod dictionary;
mod lexer;
mod phrase;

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

/// multi-character C++ operators ordered longest-first for maximal-munch lexing.
const MULTI_CHAR_OPS: &[&str] = &[
    "<<=", ">>=", "->*", "...", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "++", "--", "->",
    "::", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", ".*", "##",
];

/// compresses bundled C++ source code using token/AST compaction and base-62 macro aliasing.
pub struct Minifier;

impl Minifier {
    /// minifies input C++ source with default standard C++20 settings.
    pub fn minify(input: &str) -> String {
        Self::minify_with(input, &MinifyOptions::default())
    }

    /// minifies input C++ source according to the selected profile and C++ standard version.
    pub fn minify_with(input: &str, options: &MinifyOptions) -> String {
        match options.level {
            MinifyLevel::Standard => Self::minify_standard(input, options),
            MinifyLevel::Aggressive => Self::minify_aggressive(input, options),
        }
    }

    /// runs standard token-level minification with base-62 macros and directive compaction.
    fn minify_standard(input: &str, options: &MinifyOptions) -> String {
        let tokens = Self::lex_source(input, false);
        let insert_after = Self::define_pos(&tokens);
        let allow_keywords = !DictionaryBuilder::late_include(&tokens, insert_after);
        let (frequency, existing, _preproc_words) =
            DictionaryBuilder::analyse(&tokens, allow_keywords);
        let mut pool = MacroPool::new(&existing, !allow_keywords);
        let plan = DictionaryBuilder::optimise(frequency, &mut pool);
        Self::assemble(tokens, &plan.dictionary, &plan.definitions, options)
    }

    /// runs aggressive minification with trailing return removal, scope-safe AST
    /// alpha-renaming, digit-separator stripping, phrase aliasing, and base-62 macros.
    fn minify_aggressive(input: &str, options: &MinifyOptions) -> String {
        let stripped = PhraseCompactor::strip_return(input);
        let renamed = AlphaRenamer::rename(&stripped);
        let tokens = Self::lex_source(&renamed, true);
        let insert_after = Self::define_pos(&tokens);
        let allow_keywords = !DictionaryBuilder::late_include(&tokens, insert_after);
        let (_initial_freq, existing, preproc_words) =
            DictionaryBuilder::analyse(&tokens, allow_keywords);
        let mut pool = MacroPool::new(&existing, !allow_keywords);
        let cpp11_plus = options.std_version >= 11;

        let (tokens, phrase_defs) = PhraseCompactor::alias_phrases(
            tokens,
            &mut pool,
            allow_keywords,
            &preproc_words,
            cpp11_plus,
        );

        let phrase_macros: HashSet<String> = phrase_defs
            .iter()
            .filter_map(|line| line.strip_prefix("#define "))
            .filter_map(|rest| rest.split_whitespace().next())
            .map(str::to_string)
            .collect();

        let (mut frequency, _after_existing, _after_preproc) =
            DictionaryBuilder::analyse(&tokens, allow_keywords);
        frequency.retain(|word, _| !phrase_macros.contains(word));

        let plan = DictionaryBuilder::optimise(frequency, &mut pool);
        let mut definitions = phrase_defs;
        definitions.extend(plan.definitions);
        Self::assemble(tokens, &plan.dictionary, &definitions, options)
    }
}

#[cfg(test)]
/// unit tests for minification.
mod tests {
    use super::*;

    /// verifies `main` and directive symbols are never aliased, while conservative fallback
    /// protects keywords when a late `#include` follows the insertion point.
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
            "#ifdef LATER\n",
            "#include <string>\n",
            "#endif\n",
        );

        let minified = Minifier::minify(input);
        let include_pos = minified.rfind("#include<vector>").unwrap();
        let define_pos = minified.find("#define a very_long_constant_name").unwrap();
        assert!(define_pos > include_pos);
        assert!(minified.contains("constexpr int a=42;"));
        assert!(minified.contains("int main()"));
        assert!(minified.contains("std::cout<<s<<a;"));
    }

    /// verifies directive identifiers reserve short base-62 names for generated macros.
    #[test]
    fn macro_collisions() {
        let input = concat!(
            "#ifdef a\n",
            "#define b 1\n",
            "#endif\n",
            "int very_long_identifier_value = 0;\n",
            "int f() { return very_long_identifier_value + very_long_identifier_value + very_long_identifier_value + very_long_identifier_value; }\n",
        );

        let minified = Minifier::minify(input);
        assert!(!minified.contains("#define a very_long_identifier_value"));
        assert!(!minified.contains("#define b very_long_identifier_value"));
        assert!(minified.contains("#define c very_long_identifier_value"));
    }

    /// verifies literal preservation, standard banner, C++11+ `>>`, and operator spacing.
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
        assert!(minified.starts_with("// argo\n"));
        assert!(minified.contains("return R\"tag(// kept /* too */)tag\""));
        assert!(minified.contains("1'000'000+0xFF'AA"));
        assert!(minified.contains("a/=2;"));
        assert!(minified.contains("a/ *p"));
        assert!(minified.contains("a+ +a"));
        assert!(minified.contains("a- -a"));
        assert!(minified.contains("h< ::std::string>()"));
        assert!(Minifier::punct_space('/', '*', true));
        assert!(Minifier::punct_space('/', '/', true));
        assert!(Minifier::punct_space('*', '/', true));
        assert!(Minifier::punct_space('+', '+', true));
        assert!(Minifier::punct_space('-', '-', true));
        assert!(Minifier::punct_space('<', ':', true));
        assert!(!Minifier::punct_space('>', '>', true));
        assert!(Minifier::punct_space('>', '>', false));
        assert!(Minifier::punct_space('>', '=', true));
        assert!(Minifier::punct_space('.', '*', true));
        assert!(!Minifier::punct_space(';', '}', true));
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
        let include_pos = minified.find("#include<vector>").unwrap();
        let code_pos = minified.find("namespace").unwrap();
        let branch_pos = minified.find("#if defined(_WIN32)").unwrap();
        let define_pos = minified.find("#define a very_long_parameter_name").unwrap();
        assert!(define_pos > include_pos);
        assert!(define_pos < code_pos);
        assert!(define_pos < branch_pos);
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
        let include_pos = minified.find("#include<iostream>").unwrap();
        let ifdef_pos = minified.find("#ifdef SOME_FLAG").unwrap();
        let define_pos = minified
            .find("#define a very_long_identifier_name")
            .unwrap();
        assert!(define_pos > include_pos);
        assert!(define_pos < ifdef_pos);
    }

    /// verifies directive compaction preserves object-like vs. function-like macro syntax and
    /// strips embedded directive comments.
    #[test]
    fn preproc_compaction() {
        assert_eq!(
            Minifier::compact_preproc("#  include   <vector>  // std vec\n"),
            "#include<vector>"
        );
        assert_eq!(
            Minifier::compact_preproc("#include   \"local.hpp\"  /* local */\n"),
            "#include\"local.hpp\""
        );
        assert_eq!(
            Minifier::compact_preproc("#   define   OBJ   (x)   /* comment */ \n"),
            "#define OBJ (x)"
        );
        assert_eq!(
            Minifier::compact_preproc("#define   FN(x,  y)   ((x)  +  (y)) // sum\n"),
            "#define FN(x, y) ((x) + (y))"
        );
        assert_eq!(
            Minifier::compact_preproc("#define   LIT   \"a  /* kept */  b\"  \n"),
            "#define LIT \"a  /* kept */  b\""
        );
    }

    /// verifies base-62 pool yields 52 one-character names before two-character names.
    #[test]
    fn pool_order() {
        let mut existing = HashSet::new();
        existing.insert(String::from("a"));
        let mut pool = MacroPool::new(&existing, true);

        let first = pool.take_next();
        assert_eq!(first, "b");
        for _ in 0..50 {
            let _ = pool.take_next();
        }
        let next_two = pool.take_next();
        assert_eq!(next_two, "aa");
    }

    /// verifies trailing `return 0;` removal in `main()` leaves other return statements intact.
    #[test]
    fn strip_return() {
        let input = "int main() {\n    int x = 1;\n    if (x == 2) return 1;\n    return 0;\n}\n";
        let stripped = PhraseCompactor::strip_return(input);
        assert!(stripped.contains("return 1;"));
        assert!(!stripped.contains("return 0;"));
    }

    /// verifies alpha-renamer reuses short names across disjoint functions without touching
    /// member accesses or qualified paths.
    #[test]
    fn alpha_scopes() {
        let input = concat!(
            "struct Pair { int first_field; };\n",
            "int first_fn(int param_one) { Pair item{param_one}; return item.first_field; }\n",
            "int second_fn(int param_two) { int local_val = param_two + 1; return local_val; }\n",
        );
        let renamed = AlphaRenamer::rename(input);
        assert!(
            renamed.contains("int first_fn(int a){") || renamed.contains("int first_fn(int a) {")
        );
        assert!(renamed.contains(".first_field"));
        assert!(renamed.contains("int second_fn(int a)"));
    }
}
