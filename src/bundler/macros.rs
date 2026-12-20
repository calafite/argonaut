// author: Walter Linhares
// created: 2026-12-20
// modified: 2026-12-20
//! syntactic parsing and fixed-point reachability shaking for header macro directives.

use super::comment::strip_comments;
use super::lexer::LexUtil;
use super::{BACKSLASH, DOUBLE_UNDERSCORE, HASH, QUOTE, SINGLE_QUOTE, UNDERSCORE};
use std::collections::{HashMap, HashSet, VecDeque};

/// parsed `#define` or `#undef` directive extracted from a local header.
#[derive(Debug, Clone)]
pub struct MacroBlock {
    /// block index inside the strategy's collected block list.
    pub index: usize,

    /// identifier name defined or undefined by this directive.
    pub name: String,

    /// whether this directive is `#undef` rather than `#define`.
    pub is_undef: bool,

    /// whether this macro must be retained unconditionally (e.g. reserved or compiler-steering).
    pub always_keep: bool,

    /// identifier tokens referenced by this macro's replacement body.
    pub refs: HashSet<String>,
}

/// stateless parser and fixed-point reachability shaker for header `#define` / `#undef` blocks.
pub struct MacroShaker;

impl MacroShaker {
    /// parses a `#define` or `#undef` directive from `block_text`, returning `None` for other
    /// preprocessor directives or malformed text.
    pub fn parse_directive(block_text: &str, index: usize) -> Option<MacroBlock> {
        let clean_text = strip_comments(block_text);
        let trimmed = clean_text.trim_start();
        let after_hash = trimmed.strip_prefix(HASH)?.trim_start_matches([' ', '\t']);

        let (keyword, after_keyword) = Self::read_ident(after_hash)?;
        match keyword {
            "undef" => {
                let rest = after_keyword.trim_start_matches([' ', '\t']);
                let (name, _) = Self::read_ident(rest)?;
                Some(MacroBlock {
                    index,
                    name: name.to_string(),
                    is_undef: true,
                    always_keep: false,
                    refs: HashSet::new(),
                })
            }
            "define" => {
                let rest = after_keyword.trim_start_matches([' ', '\t']);
                let (name, after_name) = Self::read_ident(rest)?;
                let (params, body_text) = match after_name.strip_prefix('(') {
                    Some(param_start) => Self::split_params(param_start),
                    None => (HashSet::new(), after_name),
                };

                let mut refs = Self::extract_refs(body_text);
                refs.retain(|token| !params.contains(token) && token != name);

                Some(MacroBlock {
                    index,
                    name: name.to_string(),
                    is_undef: false,
                    always_keep: Self::is_reserved(name),
                    refs,
                })
            }
            _ => None,
        }
    }

    /// returns whether `name` is a reserved, compiler-steering, or feature-test macro that
    /// should always be retained when its enclosing block survives.
    pub fn is_reserved(name: &str) -> bool {
        name.starts_with(DOUBLE_UNDERSCORE)
            || name.starts_with("_GLIBCXX_")
            || name.starts_with("_POSIX_")
            || name.starts_with("_GNU_")
            || name.starts_with("_CRT_")
            || name.starts_with("_XOPEN_")
            || name.starts_with("_BSD_")
            || name == "_USE_MATH_DEFINES"
            || name == "_DEFAULT_SOURCE"
    }

    /// computes the set of surviving `MacroBlock::index` values reachable from `seed_refs` and
    /// reserved macros, retaining `#undef` only for kept or external/reserved macro names.
    pub fn shake(macros: &[MacroBlock], seed_refs: &HashSet<String>) -> HashSet<usize> {
        let mut defined_names: HashSet<&str> = HashSet::new();
        let mut name_map: HashMap<&str, Vec<usize>> = HashMap::new();
        for (pos, block) in macros.iter().enumerate() {
            if !block.is_undef {
                defined_names.insert(block.name.as_str());
                name_map.entry(block.name.as_str()).or_default().push(pos);
            }
        }

        let mut live_refs = seed_refs.clone();
        let mut kept_indices = HashSet::new();
        let mut kept_names = HashSet::new();
        let mut queue: VecDeque<String> = seed_refs.iter().cloned().collect();

        for block in macros {
            if !block.is_undef && block.always_keep && kept_indices.insert(block.index) {
                kept_names.insert(block.name.clone());
                for reference in &block.refs {
                    if live_refs.insert(reference.clone()) {
                        queue.push_back(reference.clone());
                    }
                }
            }
        }

        while let Some(symbol) = queue.pop_front() {
            if let Some(positions) = name_map.get(symbol.as_str()) {
                for &pos in positions {
                    let block = &macros[pos];
                    if kept_indices.insert(block.index) {
                        kept_names.insert(block.name.clone());
                        for reference in &block.refs {
                            if live_refs.insert(reference.clone()) {
                                queue.push_back(reference.clone());
                            }
                        }
                    }
                }
            }
        }

        for block in macros {
            if block.is_undef {
                let keep_undef = kept_names.contains(&block.name)
                    || Self::is_reserved(&block.name)
                    || !defined_names.contains(block.name.as_str());
                if keep_undef {
                    kept_indices.insert(block.index);
                }
            }
        }

        kept_indices
    }

    /// reads a leading C++ identifier token and returns it alongside the remaining slice.
    fn read_ident(text: &str) -> Option<(&str, &str)> {
        let first = text.chars().next()?;
        if !first.is_ascii_alphabetic() && first != UNDERSCORE {
            return None;
        }
        let len = text
            .find(|character: char| !LexUtil::is_ident(character))
            .unwrap_or(text.len());
        Some((&text[..len], &text[len..]))
    }

    /// splits a function-like macro parameter list after `(` into parameter names and body text.
    fn split_params(after_paren: &str) -> (HashSet<String>, &str) {
        let mut params = HashSet::new();
        let mut close_pos = None;
        for (offset, character) in after_paren.char_indices() {
            if character == ')' {
                close_pos = Some(offset);
                break;
            }
        }

        let (param_slice, body_slice) = match close_pos {
            Some(pos) => (&after_paren[..pos], &after_paren[pos + 1..]),
            None => (after_paren, ""),
        };

        let mut current = String::new();
        for character in param_slice.chars() {
            if LexUtil::is_ident(character) {
                current.push(character);
            } else if !current.is_empty() {
                if Self::starts_ident(&current) {
                    params.insert(current.clone());
                }
                current.clear();
            }
        }
        if !current.is_empty() && Self::starts_ident(&current) {
            params.insert(current);
        }

        (params, body_slice)
    }

    /// extracts identifier tokens from replacement body text while skipping strings and numbers.
    fn extract_refs(body_text: &str) -> HashSet<String> {
        let mut refs = HashSet::new();
        let mut pos = 0usize;
        while pos < body_text.len() {
            let rest = &body_text[pos..];
            let character = match rest.chars().next() {
                Some(character) => character,
                None => break,
            };

            if character == QUOTE || character == SINGLE_QUOTE {
                pos += Self::skip_quoted(rest, character);
                continue;
            }

            if character.is_ascii_digit() {
                pos += Self::skip_number(rest);
                continue;
            }

            if character.is_ascii_alphabetic() || character == UNDERSCORE {
                let len = rest
                    .find(|next: char| !LexUtil::is_ident(next))
                    .unwrap_or(rest.len());
                refs.insert(rest[..len].to_string());
                pos += len;
                continue;
            }

            pos += character.len_utf8();
        }
        refs
    }

    /// returns the byte length of a quoted string or character literal starting at `rest`.
    fn skip_quoted(rest: &str, quote: char) -> usize {
        let mut pos = quote.len_utf8();
        while pos < rest.len() {
            let character = match rest[pos..].chars().next() {
                Some(character) => character,
                None => break,
            };
            pos += character.len_utf8();
            if character == BACKSLASH {
                if let Some(escaped) = rest[pos..].chars().next() {
                    pos += escaped.len_utf8();
                }
            } else if character == quote {
                break;
            }
        }
        pos
    }

    /// returns the byte length of a numeric literal token starting at `rest`.
    fn skip_number(rest: &str) -> usize {
        let mut pos = 0usize;
        let mut prev_char: Option<char> = None;
        while pos < rest.len() {
            let character = match rest[pos..].chars().next() {
                Some(character) => character,
                None => break,
            };
            let is_exp = matches!(prev_char, Some('e' | 'E' | 'p' | 'P'))
                && (character == '+' || character == '-');
            let keep = character.is_ascii_alphanumeric()
                || character == UNDERSCORE
                || character == '.'
                || character == SINGLE_QUOTE
                || is_exp;
            if !keep {
                break;
            }
            prev_char = Some(character);
            pos += character.len_utf8();
        }
        pos
    }

    /// checks whether a scanned token starts with a valid C++ identifier prefix character.
    fn starts_ident(word: &str) -> bool {
        word.chars()
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == UNDERSCORE)
    }
}

#[cfg(test)]
/// unit tests for macro directive parsing and reachability shaking.
mod tests {
    use super::{MacroBlock, MacroShaker};
    use std::collections::HashSet;

    /// verifies unused `#define` directives are dropped while transitive chains survive.
    #[test]
    fn shake_chains() {
        let blocks = [
            MacroShaker::parse_directive("#define UNUSED_MAX 100", 0).unwrap(),
            MacroShaker::parse_directive("#define BASE_VAL 42", 1).unwrap(),
            MacroShaker::parse_directive("#define DERIVED_VAL (BASE_VAL + 1)", 2).unwrap(),
        ];

        let mut seeds = HashSet::new();
        seeds.insert("DERIVED_VAL".to_string());

        let kept = MacroShaker::shake(&blocks, &seeds);
        assert!(!kept.contains(&0));
        assert!(kept.contains(&1));
        assert!(kept.contains(&2));
    }

    /// verifies function-like macro parameters do not falsely activate external macros.
    #[test]
    fn exclude_params() {
        let blocks = [
            MacroShaker::parse_directive("#define elem 999", 0).unwrap(),
            MacroShaker::parse_directive("#define SQR(elem) ((elem) * (elem))", 1).unwrap(),
        ];

        let mut seeds = HashSet::new();
        seeds.insert("SQR".to_string());

        let kept = MacroShaker::shake(&blocks, &seeds);
        assert!(kept.contains(&1));
        assert!(!kept.contains(&0));
        assert!(!blocks[1].refs.contains("elem"));
    }

    /// verifies `#undef` survives only for kept macros, reserved names, or external macros.
    #[test]
    fn undef_rules() {
        let blocks: Vec<MacroBlock> = [
            "#define DEAD_M 1",
            "#undef DEAD_M",
            "#define LIVE_M 2",
            "#undef LIVE_M",
            "#undef EXTERNAL_M",
            "#undef __INTERNAL_M",
        ]
        .iter()
        .enumerate()
        .map(|(index, line)| MacroShaker::parse_directive(line, index).unwrap())
        .collect();

        let mut seeds = HashSet::new();
        seeds.insert("LIVE_M".to_string());

        let kept = MacroShaker::shake(&blocks, &seeds);
        assert!(!kept.contains(&0));
        assert!(!kept.contains(&1));
        assert!(kept.contains(&2));
        assert!(kept.contains(&3));
        assert!(kept.contains(&4));
        assert!(kept.contains(&5));
    }

    /// verifies reserved compiler-steering and `_GLIBCXX_*` macros are kept unconditionally.
    #[test]
    fn keep_reserved() {
        let blocks = [
            MacroShaker::parse_directive("#define _GLIBCXX_DEBUG 1", 0).unwrap(),
            MacroShaker::parse_directive("#define __CUSTOM_ATTR 1", 1).unwrap(),
            MacroShaker::parse_directive("#define _POSIX_C_SOURCE 200809L", 2).unwrap(),
            MacroShaker::parse_directive("#define NORMAL_DEAD 1", 3).unwrap(),
        ];

        let kept = MacroShaker::shake(&blocks, &HashSet::new());
        assert!(kept.contains(&0));
        assert!(kept.contains(&1));
        assert!(kept.contains(&2));
        assert!(!kept.contains(&3));
    }
}
