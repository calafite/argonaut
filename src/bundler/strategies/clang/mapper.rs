// author: Walter Linhares
// created: 2026-12-20
// modified: 2026-12-20
//! maps surviving Clang declaration spans onto Tree-sitter source blocks and members.

use super::ast_json::DeclSpan;
use crate::bundler::options::ShakeOptions;
use crate::bundler::strategies::tree_sitter::{
    AssemblyInput, BlockKind, CodeBlock, ExtractedUnit, MemberSpan, ResolveResult, SourceSlicer,
    TreeSitterShaker,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// inputs required to map Clang semantic reachability onto Tree-sitter source slices.
pub(crate) struct MapInput<'a> {
    /// extracted Tree-sitter blocks, system includes, and exact source buffers.
    pub unit: &'a ExtractedUnit,

    /// surviving top-level declaration spans from Clang reachability.
    pub top_spans: &'a [DeclSpan],

    /// per-file surviving class member declaration spans from Clang reachability.
    pub member_spans: &'a HashMap<PathBuf, Vec<DeclSpan>>,

    /// dead-code elimination scope flags.
    pub options: ShakeOptions,
}

/// stateless mapper bridging Clang AST reachability to Tree-sitter source slicing.
pub(crate) struct ClangMapper;

impl ClangMapper {
    /// maps surviving Clang spans onto Tree-sitter blocks and members, shakes header macros,
    /// and assembles the single-file C++ bundle.
    pub(crate) fn assemble(input: MapInput<'_>) -> String {
        let unit = input.unit;
        let line_map = Self::build_linemap(&unit.file_buffers);
        let top_files = Self::group_spans(input.top_spans);
        let member_files = Self::group_map(input.member_spans);
        let local_ns = Self::collect_ns(&unit.blocks);

        let mut live_blocks = HashSet::new();
        let mut using_decls = Vec::new();
        let mut alias_decls = Vec::new();
        let mut dir_blocks = Vec::new();

        for (block_idx, block) in unit.blocks.iter().enumerate() {
            if block.is_entry && input.options.keep_entry {
                continue;
            }
            match &block.kind {
                BlockKind::MacroDef { .. } | BlockKind::MacroUndef { .. } => {}
                BlockKind::Directive => {
                    live_blocks.insert(block_idx);
                }
                BlockKind::UsingDir { .. } => {
                    dir_blocks.push(block_idx);
                }
                BlockKind::UsingDecl { .. } => {
                    if Self::block_matches(block, &top_files, &line_map) {
                        live_blocks.insert(block_idx);
                    } else {
                        using_decls.push(block_idx);
                    }
                }
                BlockKind::NamespaceAlias { .. } => {
                    if Self::block_matches(block, &top_files, &line_map) {
                        live_blocks.insert(block_idx);
                    } else {
                        alias_decls.push(block_idx);
                    }
                }
                BlockKind::Regular
                | BlockKind::Operator { .. }
                | BlockKind::Concept { .. }
                | BlockKind::Specialization { .. } => {
                    if Self::block_matches(block, &top_files, &line_map) {
                        live_blocks.insert(block_idx);
                    }
                }
            }
        }

        let mut kept_members = HashMap::new();
        for &block_idx in &live_blocks {
            let block = &unit.blocks[block_idx];
            if input.options.keep_methods || block.members.is_empty() {
                continue;
            }
            let kept = Self::filter_members(block, &member_files, &top_files, &line_map);
            kept_members.insert(block_idx, kept);
        }

        let mut macro_seeds = Self::seed_idents(
            &unit.blocks,
            &live_blocks,
            &kept_members,
            input.options.keep_methods,
        );
        if input.options.keep_entry {
            TreeSitterShaker::extract_idents(&unit.entry_body, &mut macro_seeds);
        }

        Self::retain_aliases(
            &unit.blocks,
            &using_decls,
            &alias_decls,
            &mut live_blocks,
            &mut macro_seeds,
        );
        Self::retain_usings(
            &unit.blocks,
            &dir_blocks,
            &local_ns,
            &mut live_blocks,
            &mut macro_seeds,
        );

        let kept_macros = TreeSitterShaker::shake_macros_for(
            &unit.blocks,
            &macro_seeds,
            input.options.keep_entry,
        );

        let resolved = ResolveResult {
            live_blocks,
            kept_members,
            macro_seeds,
        };
        let entry_text = if input.options.keep_entry {
            Some(unit.entry_body.as_str())
        } else {
            None
        };

        SourceSlicer::assemble(AssemblyInput {
            blocks: &unit.blocks,
            resolved: &resolved,
            kept_macros: &kept_macros,
            sys_includes: &unit.system_includes,
            entry_path: &unit.entry_path,
            entry_text,
            keep_methods: input.options.keep_methods,
            dedup_includes: input.options.dedup_includes,
            banner: "Clang AST Shaker",
        })
    }

    /// precomputes 1-based line start byte offsets for every parsed source buffer.
    fn build_linemap(buffers: &HashMap<PathBuf, Vec<u8>>) -> HashMap<PathBuf, Vec<usize>> {
        let mut line_map = HashMap::new();
        for (file, bytes) in buffers {
            let mut starts = vec![0usize];
            for (pos, &byte) in bytes.iter().enumerate() {
                if byte == b'\n' {
                    starts.push(pos + 1);
                }
            }
            line_map.insert(file.clone(), starts);
        }
        line_map
    }

    /// indexes top-level `DeclSpan` slices by canonical file path.
    fn group_spans(spans: &[DeclSpan]) -> HashMap<PathBuf, Vec<&DeclSpan>> {
        let mut grouped: HashMap<PathBuf, Vec<&DeclSpan>> = HashMap::new();
        for span in spans {
            grouped.entry(span.file.clone()).or_default().push(span);
        }
        grouped
    }

    /// indexes per-file `DeclSpan` vectors into borrowed slice lookup map.
    fn group_map(spans: &HashMap<PathBuf, Vec<DeclSpan>>) -> HashMap<PathBuf, Vec<&DeclSpan>> {
        let mut grouped = HashMap::new();
        for (file, list) in spans {
            grouped.insert(file.clone(), list.iter().collect());
        }
        grouped
    }

    /// collects non-external local namespace paths present across extracted blocks.
    fn collect_ns(blocks: &[CodeBlock]) -> HashSet<Vec<String>> {
        let mut local_ns = HashSet::new();
        for block in blocks {
            let non_spec = !matches!(
                block.kind,
                BlockKind::Specialization { .. }
                    | BlockKind::UsingDir { .. }
                    | BlockKind::MacroDef { .. }
                    | BlockKind::MacroUndef { .. }
                    | BlockKind::Directive
            );
            let is_external = block
                .namespaces
                .first()
                .is_some_and(|first| first == "std" || first.starts_with("__"));
            if non_spec && !is_external {
                for prefix_len in 1..=block.namespaces.len() {
                    let prefix = block.namespaces[..prefix_len].to_vec();
                    if !prefix.iter().any(String::is_empty) {
                        local_ns.insert(prefix);
                    }
                }
            }
        }
        local_ns
    }

    /// returns whether `block`'s source span overlaps any surviving Clang span in the same file.
    fn block_matches(
        block: &CodeBlock,
        top_files: &HashMap<PathBuf, Vec<&DeclSpan>>,
        line_map: &HashMap<PathBuf, Vec<usize>>,
    ) -> bool {
        let spans = match top_files.get(&block.source_file) {
            Some(spans) => spans,
            None => return false,
        };
        let block_start = block.block_start;
        let block_end = block.block_start + block.raw_text.len();
        let line_range = Self::line_range(&block.source_file, block_start, block_end, line_map);

        spans
            .iter()
            .any(|span| Self::span_overlaps(span, block_start, block_end, line_range))
    }

    /// determines surviving member indices inside a live struct or class `CodeBlock`.
    fn filter_members(
        block: &CodeBlock,
        member_files: &HashMap<PathBuf, Vec<&DeclSpan>>,
        top_files: &HashMap<PathBuf, Vec<&DeclSpan>>,
        line_map: &HashMap<PathBuf, Vec<usize>>,
    ) -> HashSet<usize> {
        let empty = Vec::new();
        let file_members = member_files.get(&block.source_file).unwrap_or(&empty);
        let file_tops = top_files.get(&block.source_file).unwrap_or(&empty);
        let mut kept = HashSet::new();

        for (member_idx, member) in block.members.iter().enumerate() {
            if Self::keep_member(
                member,
                &block.source_file,
                file_members,
                file_tops,
                line_map,
            ) {
                kept.insert(member_idx);
            }
        }
        kept
    }

    /// checks whether an individual class member must be retained.
    fn keep_member(
        member: &MemberSpan,
        source_file: &PathBuf,
        file_members: &[&DeclSpan],
        file_tops: &[&DeclSpan],
        line_map: &HashMap<PathBuf, Vec<usize>>,
    ) -> bool {
        if !member.is_method && member.is_special {
            return true;
        }
        if member.is_virtual {
            return true;
        }

        let line_range = Self::line_range(source_file, member.start, member.end, line_map);
        let in_members = file_members
            .iter()
            .any(|span| Self::span_overlaps(span, member.start, member.end, line_range));
        if in_members {
            return true;
        }

        if !member.is_method {
            return file_tops
                .iter()
                .any(|span| Self::span_overlaps(span, member.start, member.end, line_range));
        }
        false
    }

    /// checks whether a Clang `DeclSpan` overlaps `[start, end)` by byte offset or line fallback.
    fn span_overlaps(
        span: &DeclSpan,
        start: usize,
        end: usize,
        line_range: Option<(usize, usize)>,
    ) -> bool {
        if let (Some(span_begin), Some(span_end)) = (span.begin, span.end) {
            if span_begin == span_end {
                return start <= span_begin && span_begin <= end;
            }
            return start < span_end && span_begin < end;
        }
        if let (Some(span_line), Some((first_line, last_line))) = (span.line, line_range) {
            return span_line >= first_line && span_line <= last_line;
        }
        false
    }

    /// converts byte interval `[start, end)` into an inclusive 1-based `(first_line, last_line)`.
    fn line_range(
        file: &PathBuf,
        start: usize,
        end: usize,
        line_map: &HashMap<PathBuf, Vec<usize>>,
    ) -> Option<(usize, usize)> {
        let starts = line_map.get(file)?;
        let first_line = starts.partition_point(|&offset| offset <= start);
        let end_probe = end.saturating_sub(1).max(start);
        let last_line = starts.partition_point(|&offset| offset <= end_probe);
        Some((first_line.max(1), last_line.max(1)))
    }

    /// collects identifier tokens from all surviving blocks and kept class member slices.
    fn seed_idents(
        blocks: &[CodeBlock],
        live_blocks: &HashSet<usize>,
        kept_members: &HashMap<usize, HashSet<usize>>,
        keep_methods: bool,
    ) -> HashSet<String> {
        let mut seeds = HashSet::new();
        for &block_idx in live_blocks {
            let block = &blocks[block_idx];
            if keep_methods || block.members.is_empty() {
                TreeSitterShaker::extract_idents(&block.raw_text, &mut seeds);
                continue;
            }
            if let Some(brace_pos) = block.raw_text.find('{') {
                TreeSitterShaker::extract_idents(&block.raw_text[..brace_pos], &mut seeds);
            }
            if let Some(kept_set) = kept_members.get(&block_idx) {
                for &member_idx in kept_set {
                    let member = &block.members[member_idx];
                    let rel_start = member.start.saturating_sub(block.block_start);
                    let rel_end = member
                        .end
                        .saturating_sub(block.block_start)
                        .min(block.raw_text.len());
                    if rel_start <= rel_end {
                        TreeSitterShaker::extract_idents(
                            &block.raw_text[rel_start..rel_end],
                            &mut seeds,
                        );
                    }
                }
            }
        }
        seeds
    }

    /// retains unreferenced `using` declarations and namespace aliases whose alias appears in
    /// surviving source identifiers.
    fn retain_aliases(
        blocks: &[CodeBlock],
        using_decls: &[usize],
        alias_decls: &[usize],
        live_blocks: &mut HashSet<usize>,
        macro_seeds: &mut HashSet<String>,
    ) {
        loop {
            let mut changed = false;
            for &block_idx in using_decls.iter().chain(alias_decls.iter()) {
                if live_blocks.contains(&block_idx) {
                    continue;
                }
                let block = &blocks[block_idx];
                let alias_name = match &block.kind {
                    BlockKind::UsingDecl { alias, .. }
                    | BlockKind::NamespaceAlias { alias, .. } => alias,
                    _ => continue,
                };
                if macro_seeds.contains(alias_name) {
                    live_blocks.insert(block_idx);
                    TreeSitterShaker::extract_idents(&block.raw_text, macro_seeds);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    /// retains `using namespace ns;` directives when `ns` is external or has surviving blocks.
    fn retain_usings(
        blocks: &[CodeBlock],
        dir_blocks: &[usize],
        local_ns: &HashSet<Vec<String>>,
        live_blocks: &mut HashSet<usize>,
        macro_seeds: &mut HashSet<String>,
    ) {
        for &dir_idx in dir_blocks {
            let block = &blocks[dir_idx];
            let target_ns = match &block.kind {
                BlockKind::UsingDir { namespace } => namespace,
                _ => continue,
            };
            let mut full_target = block.namespaces.clone();
            full_target.extend(target_ns.iter().cloned());

            let external = !local_ns.contains(target_ns) && !local_ns.contains(&full_target);
            let has_live = live_blocks.iter().any(|&live_idx| {
                let live = &blocks[live_idx];
                !matches!(live.kind, BlockKind::UsingDir { .. })
                    && (live.namespaces.starts_with(target_ns)
                        || (!full_target.is_empty() && live.namespaces.starts_with(&full_target)))
            });

            if external || has_live {
                live_blocks.insert(dir_idx);
                TreeSitterShaker::extract_idents(&block.raw_text, macro_seeds);
            }
        }
    }
}
