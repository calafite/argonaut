// author: Walter Linhares
// created: 2026-12-20
// modified: 2026-12-20

//! AST trailing-return stripping and greedy multi-token phrase macro aliasing.

use super::dictionary::{MacroPool, PREPROC_PROTECTED};
use super::*;
use std::collections::{HashMap, HashSet};
use tree_sitter::{Node, Parser};

/// maximum number of greedy phrase aliasing passes executed in aggressive mode.
const MAX_PASSES: usize = 32;

/// minimum token count for a multi-token phrase macro candidate.
const MIN_TOKENS: usize = 2;

/// maximum token count for a multi-token phrase macro candidate.
const MAX_TOKENS: usize = 5;

/// candidate multi-token phrase selected for macro substitution.
struct PhraseChoice {
    /// exact net byte savings achieved by aliasing all occurrences of `text`.
    savings: isize,

    /// rendered C++ replacement body emitted in `#define <macro> <text>`.
    text: String,

    /// non-overlapping `(start, end)` token index spans to replace.
    ranges: Vec<(usize, usize)>,
}

/// performs aggressive AST micro-cleanups and greedy multi-token phrase compaction.
pub(super) struct PhraseCompactor;

impl PhraseCompactor {
    /// removes a trailing `return 0;` statement directly at the end of `main()`.
    pub(super) fn strip_return(source: &str) -> String {
        let mut parser = Parser::new();
        if parser
            .set_language(&tree_sitter_cpp::LANGUAGE.into())
            .is_err()
        {
            return source.to_string();
        }

        let tree = match parser.parse(source, None) {
            Some(tree) => tree,
            None => return source.to_string(),
        };

        let bytes = source.as_bytes();
        let main_body = match Self::find_main(tree.root_node(), bytes) {
            Some(body) => body,
            None => return source.to_string(),
        };

        let mut last_node = None;
        let mut cursor = main_body.walk();
        for child in main_body.named_children(&mut cursor) {
            if child.kind() != "comment" {
                last_node = Some(child);
            }
        }

        let return_node = match last_node {
            Some(node) if node.kind() == "return_statement" => node,
            _ => return source.to_string(),
        };
        if return_node.has_error() || !Self::is_zero(return_node, bytes) {
            return source.to_string();
        }

        let mut output = String::with_capacity(source.len());
        output.push_str(&source[..return_node.start_byte()]);
        output.push_str(&source[return_node.end_byte()..]);
        output
    }

    /// greedily aliases repeated balanced multi-token phrases into single-word macros.
    pub(super) fn alias_phrases(
        mut tokens: Vec<Token>,
        pool: &mut MacroPool,
        allow_phrases: bool,
        preproc_words: &HashSet<String>,
        cpp11_plus: bool,
    ) -> (Vec<Token>, Vec<String>) {
        if !allow_phrases {
            return (tokens, Vec::new());
        }

        let mut definitions = Vec::new();
        for _pass_index in 0..MAX_PASSES {
            let macro_name = pool.peek_next();
            let candidate = Self::best_phrase(&tokens, &macro_name, preproc_words, cpp11_plus);
            let (phrase_text, ranges) = match candidate {
                Some(chosen) => chosen,
                None => break,
            };

            let assigned = pool.take_next();
            tokens = Self::replace_ranges(tokens, &ranges, &assigned);
            definitions.push(format!("#define {assigned} {phrase_text}"));
        }

        (tokens, definitions)
    }

    /// locates the compound body of the top-level `main` function definition.
    fn find_main<'a>(root_node: Node<'a>, bytes: &[u8]) -> Option<Node<'a>> {
        let mut cursor = root_node.walk();
        for child in root_node.named_children(&mut cursor) {
            if child.kind() != "function_definition" {
                continue;
            }
            let declarator = match child.child_by_field_name("declarator") {
                Some(node) => node,
                None => continue,
            };
            if Self::main_declarator(declarator, bytes) {
                return child.child_by_field_name("body");
            }
        }
        None
    }

    /// verifies that `declarator` declares an unqualified function named `main`.
    fn main_declarator(declarator: Node, bytes: &[u8]) -> bool {
        if declarator.kind() != "function_declarator" {
            return false;
        }
        let inner = match declarator.child_by_field_name("declarator") {
            Some(node) => node,
            None => return false,
        };
        if inner.kind() != "identifier" {
            return false;
        }
        match inner.utf8_text(bytes) {
            Ok(text) => text.trim() == "main",
            Err(_) => false,
        }
    }

    /// checks whether `return_node` returns the integer literal `0`.
    fn is_zero(return_node: Node, bytes: &[u8]) -> bool {
        let mut value_node = None;
        let mut cursor = return_node.walk();
        for child in return_node.named_children(&mut cursor) {
            if child.kind() == "comment" {
                continue;
            }
            if value_node.is_some() {
                return false;
            }
            value_node = Some(child);
        }
        let literal = match value_node {
            Some(node) if node.kind() == "number_literal" => node,
            _ => return false,
        };
        match literal.utf8_text(bytes) {
            Ok(text) => text.trim() == "0",
            Err(_) => false,
        }
    }

    /// finds the highest-savings balanced phrase across all candidate spans in `tokens`.
    fn best_phrase(
        tokens: &[Token],
        macro_name: &str,
        preproc_words: &HashSet<String>,
        cpp11_plus: bool,
    ) -> Option<(String, Vec<(usize, usize)>)> {
        let mut candidates: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        for span_len in MIN_TOKENS..=MAX_TOKENS {
            if tokens.len() < span_len {
                break;
            }
            for start_index in 0..=(tokens.len() - span_len) {
                let end_index = start_index + span_len;
                let slice = &tokens[start_index..end_index];
                if !Self::valid_slice(slice, preproc_words) {
                    continue;
                }
                let phrase_text = Minifier::render_slice(slice, cpp11_plus);
                let ranges = candidates.entry(phrase_text).or_default();
                let overlaps = ranges
                    .last()
                    .is_some_and(|&(_, prev_end)| start_index < prev_end);
                if !overlaps {
                    ranges.push((start_index, end_index));
                }
            }
        }

        let macro_token = Token::Word(macro_name.to_string());
        let mut best_choice: Option<PhraseChoice> = None;
        for (phrase_text, ranges) in candidates {
            if ranges.len() < 2 {
                continue;
            }
            let savings = Self::exact_savings(
                tokens,
                &ranges,
                &phrase_text,
                &macro_token,
                macro_name.len(),
                cpp11_plus,
            );
            if savings <= 0 {
                continue;
            }
            let replace_best = match &best_choice {
                None => true,
                Some(best) => {
                    savings > best.savings || (savings == best.savings && phrase_text < best.text)
                }
            };
            if replace_best {
                best_choice = Some(PhraseChoice {
                    savings,
                    text: phrase_text,
                    ranges,
                });
            }
        }

        best_choice.map(|chosen| (chosen.text, chosen.ranges))
    }

    /// checks whether `slice` is a balanced, directive-free phrase eligible for macro aliasing.
    fn valid_slice(slice: &[Token], preproc_words: &HashSet<String>) -> bool {
        let mut has_word = false;
        let mut paren_depth = 0isize;
        let mut square_depth = 0isize;
        let mut brace_depth = 0isize;
        let mut angle_depth = 0isize;

        for token in slice {
            match token {
                Token::Preproc(_) | Token::StringLiteral(_) | Token::CharLiteral(_) => {
                    return false;
                }
                Token::Word(word) => {
                    has_word = true;
                    if word == "main"
                        || word == "u8"
                        || PREPROC_PROTECTED.contains(&word.as_str())
                        || preproc_words.contains(word)
                    {
                        return false;
                    }
                }
                Token::Punctuation(punctuation) => {
                    let at_base = paren_depth == 0
                        && square_depth == 0
                        && brace_depth == 0
                        && angle_depth == 0;
                    if punctuation == "," && at_base {
                        return false;
                    }
                    match punctuation.as_str() {
                        "(" => paren_depth += 1,
                        ")" => paren_depth -= 1,
                        "[" => square_depth += 1,
                        "]" => square_depth -= 1,
                        "{" => brace_depth += 1,
                        "}" => brace_depth -= 1,
                        "<" => angle_depth += 1,
                        ">" => angle_depth -= 1,
                        _ => {}
                    }
                    if paren_depth < 0 || square_depth < 0 || brace_depth < 0 || angle_depth < 0 {
                        return false;
                    }
                }
            }
        }

        has_word && paren_depth == 0 && square_depth == 0 && brace_depth == 0 && angle_depth == 0
    }

    /// computes exact net byte savings accounting for boundary spacing and `#define` overhead.
    fn exact_savings(
        tokens: &[Token],
        ranges: &[(usize, usize)],
        phrase_text: &str,
        macro_token: &Token,
        macro_len: usize,
        cpp11_plus: bool,
    ) -> isize {
        let phrase_len = phrase_text.len();
        let def_cost = (10 + macro_len + phrase_len) as isize;
        let mut total_saved = 0isize;

        for (range_index, &(start_index, end_index)) in ranges.iter().enumerate() {
            let prev_end = if range_index > 0 {
                Some(ranges[range_index - 1].1)
            } else {
                None
            };
            let next_start = if range_index + 1 < ranges.len() {
                Some(ranges[range_index + 1].0)
            } else {
                None
            };

            let left_before = if start_index > 0
                && Minifier::needs_gap(&tokens[start_index - 1], &tokens[start_index], cpp11_plus)
            {
                1
            } else {
                0
            };
            let right_before = if next_start != Some(end_index)
                && end_index < tokens.len()
                && Minifier::needs_gap(&tokens[end_index - 1], &tokens[end_index], cpp11_plus)
            {
                1
            } else {
                0
            };

            let left_after = if prev_end == Some(start_index)
                || (start_index > 0
                    && Minifier::needs_gap(&tokens[start_index - 1], macro_token, cpp11_plus))
            {
                1
            } else {
                0
            };
            let right_after = if next_start != Some(end_index)
                && end_index < tokens.len()
                && Minifier::needs_gap(macro_token, &tokens[end_index], cpp11_plus)
            {
                1
            } else {
                0
            };

            let before_bytes = (phrase_len + left_before + right_before) as isize;
            let after_bytes = (macro_len + left_after + right_after) as isize;
            total_saved += before_bytes - after_bytes;
        }

        total_saved - def_cost
    }

    /// replaces all selected non-overlapping token spans with `Token::Word(macro_name)`.
    fn replace_ranges(
        tokens: Vec<Token>,
        ranges: &[(usize, usize)],
        macro_name: &str,
    ) -> Vec<Token> {
        let mut next_tokens = Vec::with_capacity(tokens.len());
        let mut cursor = 0usize;
        let mut skip_until = 0usize;

        for (index, token) in tokens.into_iter().enumerate() {
            if index < skip_until {
                continue;
            }
            if cursor < ranges.len() && ranges[cursor].0 == index {
                next_tokens.push(Token::Word(macro_name.to_string()));
                skip_until = ranges[cursor].1;
                cursor += 1;
            } else {
                next_tokens.push(token);
            }
        }
        next_tokens
    }
}
