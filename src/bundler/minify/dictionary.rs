// author: Walter Linhares
// created: 2026-12-20
// modified: 2026-12-20

//! base-62 macro pool allocation and profitability analysis for token minification.

use super::*;
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
};

/// leading alphabetic characters permitted as the start of a C++ identifier.
const LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";

/// alphanumeric base-62 characters permitted after the first character of a C++ identifier.
const BASE_CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

/// preprocessor keywords, program entry symbol, literal prefixes, and alternative operator
/// tokens that must never be aliased or chosen as generated macro names.
pub(super) const PREPROC_PROTECTED: &[&str] = &[
    "define",
    "undef",
    "include",
    "include_next",
    "if",
    "ifdef",
    "ifndef",
    "elif",
    "else",
    "endif",
    "defined",
    "pragma",
    "error",
    "warning",
    "line",
    "main",
    "u8",
    "and",
    "or",
    "not",
    "xor",
    "bitand",
    "bitor",
    "compl",
    "and_eq",
    "or_eq",
    "not_eq",
    "xor_eq",
];

/// full conservative C++ keyword and standard namespace list used when an `#include` directive
/// appears after the macro insertion point.
pub(super) const CONSERVATIVE_RESERVED: &[&str] = &[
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

/// collision-free identifier generator yielding shortest valid base-62 C++ macro names first.
#[derive(Debug, Clone)]
pub(super) struct MacroPool {
    /// identifiers that cannot be issued as generated macro names.
    reserved: HashSet<String>,

    /// next unissued slot index in base-62 enumeration order.
    slot_index: usize,
}

impl MacroPool {
    /// creates a pool excluding `existing` identifiers, protected directive keywords, and
    /// optionally the conservative C++ keyword table.
    pub(super) fn new(existing: &HashSet<String>, conservative: bool) -> Self {
        let mut reserved = existing.clone();
        for keyword in PREPROC_PROTECTED {
            reserved.insert((*keyword).to_string());
        }
        if conservative {
            for keyword in CONSERVATIVE_RESERVED {
                reserved.insert((*keyword).to_string());
            }
        }
        Self {
            reserved,
            slot_index: 0,
        }
    }

    /// returns the next available macro identifier without advancing the pool cursor.
    pub(super) fn peek_next(&self) -> String {
        let mut cursor = self.slot_index;
        loop {
            let candidate = Self::encode_slot(cursor);
            if !self.reserved.contains(&candidate) {
                return candidate;
            }
            cursor += 1;
        }
    }

    /// reserves and returns the next available macro identifier, advancing the pool cursor.
    pub(super) fn take_next(&mut self) -> String {
        loop {
            let candidate = Self::encode_slot(self.slot_index);
            self.slot_index += 1;
            if self.reserved.insert(candidate.clone()) {
                return candidate;
            }
        }
    }

    /// maps `slot_index` to 1-character (`52`), 2-character (`3,224`), or 3+-character base-62 names.
    fn encode_slot(slot_index: usize) -> String {
        let letter_count = LETTERS.len();
        let base_count = BASE_CHARS.len();
        let two_count = letter_count * base_count;
        let three_count = two_count * base_count;

        if slot_index < letter_count {
            return (LETTERS[slot_index] as char).to_string();
        }

        let after_one = slot_index - letter_count;
        if after_one < two_count {
            let first_char = LETTERS[after_one / base_count] as char;
            let second_char = BASE_CHARS[after_one % base_count] as char;
            return format!("{first_char}{second_char}");
        }

        let after_two = after_one - two_count;
        if after_two < three_count {
            let first_char = LETTERS[after_two / (base_count * base_count)] as char;
            let second_char = BASE_CHARS[(after_two / base_count) % base_count] as char;
            let third_char = BASE_CHARS[after_two % base_count] as char;
            return format!("{first_char}{second_char}{third_char}");
        }

        let overflow = after_two - three_count;
        format!("Z{overflow}")
    }
}

/// token substitution map and ordered `#define` directives produced by minification analysis.
#[derive(Debug, Default, Clone)]
pub(super) struct AliasPlan {
    /// maps original C++ word tokens to generated macro names.
    pub dictionary: HashMap<String, String>,

    /// emitted `#define <macro> <word>` lines without trailing newlines.
    pub definitions: Vec<String>,
}

/// frequency analyzer and exact-cost optimizer for single-token macro substitution.
pub(super) struct DictionaryBuilder;

impl DictionaryBuilder {
    /// checks whether any preprocessor directive after `insert_after` is an `#include`.
    pub(super) fn late_include(tokens: &[Token], insert_after: Option<usize>) -> bool {
        let start_index = match insert_after {
            Some(position) => position + 1,
            None => 0,
        };
        tokens
            .iter()
            .skip(start_index)
            .any(|token| matches!(token, Token::Preproc(line) if Self::is_include(line)))
    }

    /// collects identifier frequencies, all existing identifiers, and protected preprocessor words.
    pub(super) fn analyse(
        tokens: &[Token],
        allow_keywords: bool,
    ) -> (HashMap<String, usize>, HashSet<String>, HashSet<String>) {
        let mut counts = HashMap::new();
        let mut existing = HashSet::new();
        let mut preproc_words = HashSet::new();
        let mut after_literal = false;

        for token in tokens {
            match token {
                Token::Word(word) => {
                    existing.insert(word.clone());
                    if after_literal {
                        preproc_words.insert(word.clone());
                    } else {
                        *counts.entry(word.clone()).or_insert(0) += 1;
                    }
                    after_literal = false;
                }
                Token::Preproc(line) => {
                    Self::collect_preproc(line, &mut existing, &mut preproc_words);
                    after_literal = false;
                }
                Token::StringLiteral(_) | Token::CharLiteral(_) => {
                    after_literal = true;
                }
                Token::Punctuation(_) => {
                    after_literal = false;
                }
            }
        }

        let frequency = counts
            .into_iter()
            .filter(|(word, _)| Self::candidate_word(word, allow_keywords, &preproc_words))
            .collect();
        (frequency, existing, preproc_words)
    }

    /// selects profitable macro substitutions using exact 10-byte `#define` overhead accounting.
    pub(super) fn optimise(frequency: HashMap<String, usize>, pool: &mut MacroPool) -> AliasPlan {
        let mut ranked: Vec<_> = frequency.into_iter().collect();
        ranked.sort_by_key(Self::rank_entry);

        let mut dictionary = HashMap::new();
        let mut definitions = Vec::new();
        for (word, count) in ranked {
            let macro_name = pool.peek_next();
            let macro_len = macro_name.len();
            let def_cost = 10 + macro_len + word.len();
            let old_bytes = word.len() * count;
            let new_bytes = macro_len * count;
            let savings = old_bytes as isize - new_bytes as isize - def_cost as isize;
            if savings > 0 {
                let assigned = pool.take_next();
                dictionary.insert(word.clone(), assigned.clone());
                definitions.push(format!("#define {assigned} {word}"));
            }
        }
        AliasPlan {
            dictionary,
            definitions,
        }
    }

    /// extracts identifiers from a preprocessor directive into `existing` and `preproc_words`.
    fn collect_preproc(
        line: &str,
        existing: &mut HashSet<String>,
        preproc_words: &mut HashSet<String>,
    ) {
        let is_inc = Self::is_include(line);
        let mut in_string = false;
        let mut in_angle = false;
        let mut escape = false;
        let mut current = String::new();

        for character in line.chars() {
            if in_string {
                if escape {
                    escape = false;
                } else if character == BACKSLASH {
                    escape = true;
                } else if character == QUOTE {
                    in_string = false;
                }
                continue;
            }
            if is_inc && in_angle {
                if character == '>' {
                    in_angle = false;
                }
                continue;
            }
            if character == QUOTE {
                Self::flush_word(&mut current, existing, preproc_words);
                in_string = true;
                continue;
            }
            if is_inc && character == '<' {
                Self::flush_word(&mut current, existing, preproc_words);
                in_angle = true;
                continue;
            }
            if LexUtil::is_ident(character) {
                current.push(character);
            } else {
                Self::flush_word(&mut current, existing, preproc_words);
            }
        }
        Self::flush_word(&mut current, existing, preproc_words);
    }

    /// records a scanned directive identifier into `existing` and `preproc_words`.
    fn flush_word(
        current: &mut String,
        existing: &mut HashSet<String>,
        preproc_words: &mut HashSet<String>,
    ) {
        if current.is_empty() {
            return;
        }
        existing.insert(current.clone());
        preproc_words.insert(current.clone());
        current.clear();
    }

    /// returns whether `line` is an `#include` or `#include_next` directive.
    pub(super) fn is_include(line: &str) -> bool {
        matches!(Self::directive_name(line), Some("include" | "include_next"))
    }

    /// extracts the leading directive keyword from a preprocessor line.
    fn directive_name(line: &str) -> Option<&str> {
        let trimmed = Minifier::skip_ws(line);
        let after_hash = Minifier::skip_ws(trimmed.strip_prefix(HASH)?);
        let end_index = after_hash
            .find(|character: char| !LexUtil::is_ident(character))
            .unwrap_or(after_hash.len());
        if end_index == 0 {
            return None;
        }
        Some(&after_hash[..end_index])
    }

    /// determines whether `word` is eligible for macro aliasing.
    fn candidate_word(word: &str, allow_keywords: bool, preproc_words: &HashSet<String>) -> bool {
        if word.len() < 2 {
            return false;
        }
        let first_char = match word.chars().next() {
            Some(character) => character,
            None => return false,
        };
        if first_char.is_ascii_digit() || word.starts_with(DOUBLE_UNDERSCORE) {
            return false;
        }
        if PREPROC_PROTECTED.contains(&word) || preproc_words.contains(word) {
            return false;
        }
        if !allow_keywords && CONSERVATIVE_RESERVED.contains(&word) {
            return false;
        }
        true
    }

    /// orders candidates by descending occurrence count, descending length, and ascending text.
    fn rank_entry((word, count): &(String, usize)) -> (Reverse<usize>, Reverse<usize>, String) {
        (Reverse(*count), Reverse(word.len()), word.clone())
    }
}
