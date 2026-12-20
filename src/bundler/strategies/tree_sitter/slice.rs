// author: Walter Linhares
// created: 2026-12-20
// modified: 2026-12-20

//! source slicing for pruned class members and namespace-grouped bundle assembly.

use super::CodeBlock;
use super::ast::{BlockKind, MemberSpan};
use super::resolve::ResolveResult;
use crate::bundler::hygiene::BundleHygiene;
use crate::bundler::includes::{IncludeEntry, IncludePruner};
use std::collections::HashSet;
use std::path::Path;

/// inputs required to slice surviving declarations and assemble the single-file bundle.
pub(crate) struct AssemblyInput<'a> {
    /// all collected library and entry blocks in original traversal order.
    pub blocks: &'a [CodeBlock],

    /// semantic reachability resolution result.
    pub resolved: &'a ResolveResult,

    /// indices of surviving `#define` and `#undef` macro blocks.
    pub kept_macros: &'a HashSet<usize>,

    /// system `#include` directives tagged with declaring file provenance.
    pub sys_includes: &'a [IncludeEntry],

    /// canonical path of the entry translation unit.
    pub entry_path: &'a Path,

    /// verbatim entry body text when `--keep-entry` is active, or `None` when shaken.
    pub entry_text: Option<&'a str>,

    /// whether to preserve all members inside surviving structs and classes.
    pub keep_methods: bool,

    /// whether to omit standard C++ headers covered by `<bits/stdc++.h>`.
    pub dedup_includes: bool,

    /// strategy label displayed in the generated output banner.
    pub banner: &'a str,
}

/// stateless source slicer and namespace-grouped C++ bundle assembler.
pub(crate) struct SourceSlicer;

impl SourceSlicer {
    /// removes pruned member spans from a class or struct's `raw_text` in reverse byte-offset
    /// order so surrounding declarations, access specifiers, and braces stay intact.
    pub(crate) fn slice_class(
        raw_text: &str,
        block_start: usize,
        members: &[MemberSpan],
        kept_set: &HashSet<usize>,
    ) -> String {
        let mut removals = Vec::new();
        for (m_idx, member) in members.iter().enumerate() {
            if kept_set.contains(&m_idx) {
                continue;
            }
            let rel_start = member.start.saturating_sub(block_start);
            let rel_end = member.end.saturating_sub(block_start).min(raw_text.len());
            if rel_start <= rel_end {
                removals.push((rel_start, rel_end));
            }
        }

        removals.sort_by_key(|left| std::cmp::Reverse(left.0));

        let mut sliced = raw_text.to_string();
        for (start, end) in removals {
            if start > end || end > sliced.len() {
                continue;
            }
            let (cut_start, cut_end) = Self::expand_line(&sliced, start, end);
            sliced.replace_range(cut_start..cut_end, "");
        }
        sliced
    }

    /// expands a removal span to cover its full line only when nothing precedes `start` or
    /// follows `end` on that line other than horizontal whitespace.
    fn expand_line(text: &str, start: usize, end: usize) -> (usize, usize) {
        let line_start = match text[..start].rfind('\n') {
            Some(pos) => pos + 1,
            None => 0,
        };
        let only_leading = text[line_start..start]
            .chars()
            .all(|character| matches!(character, ' ' | '\t'));
        if !only_leading {
            return (start, end);
        }

        let after_end = &text[end..];
        let mut trail_len = 0usize;
        let mut found_eol = false;
        for character in after_end.chars() {
            if matches!(character, ' ' | '\t') {
                trail_len += character.len_utf8();
            } else if character == '\r' {
                trail_len += 1;
            } else if character == '\n' {
                trail_len += 1;
                found_eol = true;
                break;
            } else {
                break;
            }
        }

        if found_eol {
            (line_start, end + trail_len)
        } else {
            (start, end)
        }
    }

    /// slices surviving blocks, prunes system includes, groups declarations by contiguous
    /// namespace path, and normalizes output whitespace.
    pub(crate) fn assemble(input: AssemblyInput<'_>) -> String {
        let mut live_files = HashSet::new();
        live_files.insert(input.entry_path.to_path_buf());

        let mut lib_kept = Vec::new();
        let mut entry_kept = Vec::new();

        for (idx, block) in input.blocks.iter().enumerate() {
            if block.is_entry && input.entry_text.is_some() {
                continue;
            }

            let is_macro = matches!(
                block.kind,
                BlockKind::MacroDef { .. } | BlockKind::MacroUndef { .. }
            );
            let is_alive = if is_macro {
                input.kept_macros.contains(&idx)
            } else {
                input.resolved.live_blocks.contains(&idx)
            };
            if !is_alive {
                continue;
            }

            let raw = if !input.keep_methods && !block.members.is_empty() {
                let empty_set = HashSet::new();
                let kept_set = input.resolved.kept_members.get(&idx).unwrap_or(&empty_set);
                Self::slice_class(&block.raw_text, block.block_start, &block.members, kept_set)
            } else {
                block.raw_text.clone()
            };

            let clean_block = BundleHygiene::strip_block(&raw);
            let trimmed = clean_block.trim();
            if trimmed.is_empty() {
                continue;
            }

            live_files.insert(block.source_file.clone());
            let ns_pairs: Vec<(String, bool)> = block
                .namespaces
                .iter()
                .enumerate()
                .map(|(pos, name)| {
                    let is_inline = block.inline_mask.get(pos).copied().unwrap_or(false);
                    (name.clone(), is_inline)
                })
                .collect();

            if block.is_entry {
                entry_kept.push((ns_pairs, trimmed.to_string()));
            } else {
                lib_kept.push((ns_pairs, trimmed.to_string()));
            }
        }

        let pruned_includes = IncludePruner::prune(
            input.sys_includes,
            &live_files,
            input.entry_path,
            input.dedup_includes,
        );

        let mut output = String::new();
        output
            .push_str("// ====================================================================\n");
        output.push_str(&format!("// Bundled by Argonaut ({})\n", input.banner));
        output.push_str(
            "// ====================================================================\n\n",
        );

        for header in pruned_includes {
            output.push_str(&format!("#include {}\n", header));
        }

        output.push('\n');

        Self::emit_grouped(&lib_kept, &mut output);

        match input.entry_text {
            Some(verbatim) => {
                let clean_entry = BundleHygiene::strip_block(verbatim);
                output.push_str(&clean_entry);
            }
            None => {
                Self::emit_grouped(&entry_kept, &mut output);
            }
        }

        BundleHygiene::collapse_blanks(&output)
    }

    /// emits blocks grouped by contiguous `(namespace_name, is_inline)` prefixes.
    fn emit_grouped(blocks: &[(Vec<(String, bool)>, String)], output: &mut String) {
        let mut current_ns: Vec<(String, bool)> = Vec::new();
        for (target_ns, block_text) in blocks {
            let mut common_len = 0usize;
            for (curr, target) in current_ns.iter().zip(target_ns.iter()) {
                if curr == target {
                    common_len += 1;
                } else {
                    break;
                }
            }

            while current_ns.len() > common_len {
                current_ns.pop();
                output.push_str("}\n");
            }

            for (space, is_inline) in target_ns.iter().skip(common_len) {
                if space.is_empty() {
                    output.push_str("namespace {\n");
                } else if *is_inline {
                    output.push_str(&format!("inline namespace {} {{\n", space));
                } else {
                    output.push_str(&format!("namespace {} {{\n", space));
                }
                current_ns.push((space.clone(), *is_inline));
            }

            output.push_str(block_text);
            output.push_str("\n\n");
        }

        if !current_ns.is_empty() {
            while current_ns.pop().is_some() {
                output.push_str("}\n");
            }
            output.push('\n');
        }
    }
}
