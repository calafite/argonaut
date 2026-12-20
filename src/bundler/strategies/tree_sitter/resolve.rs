// author: Walter Linhares
// created: 2026-12-20
// modified: 2026-12-20

//! namespace-aware, arity-aware, and protocol-aware fixed-point reachability resolver.

use super::BundleUtilities;
use super::CodeBlock;
use super::ast::{ArityRange, BlockKind, UsingKind};
use super::scope::{BlockRefs, ScopeWalker, ScopedRef};
use crate::bundler::comment::strip_comments;
use crate::bundler::lexer::LexUtil;
use crate::bundler::options::ShakeOptions;
use std::collections::{HashMap, HashSet, VecDeque};
use tree_sitter::{Node, Parser};

/// operators implicitly invoked by standard library algorithms, containers, and streams.
const STL_OPS: &[&str] = &["<", "==", "!=", "<=>", "<<", ">>", "()"];

/// standard STL nested type aliases kept when appearing inside live classes.
const TRAIT_TYPES: &[&str] = &[
    "value_type",
    "difference_type",
    "pointer",
    "reference",
    "const_pointer",
    "const_reference",
    "iterator_category",
    "iterator_concept",
    "key_type",
    "mapped_type",
    "size_type",
];

/// output of fixed-point semantic reachability resolution.
#[derive(Debug, Default)]
pub(crate) struct ResolveResult {
    /// indices of surviving non-macro blocks, directives, aliases, and specializations.
    pub live_blocks: HashSet<usize>,

    /// per-class indices of surviving `MemberSpan` items for each live struct or class block.
    pub kept_members: HashMap<usize, HashSet<usize>>,

    /// identifier seeds gathered from surviving code for header `#define` macro shaking.
    pub macro_seeds: HashSet<String>,
}

/// metadata for an out-of-line method definition or declaration belonging to a class or struct.
struct MethodBlock {
    /// block index in the unified `blocks` slice.
    block_idx: usize,

    /// leaf method or operator name.
    method_name: String,

    /// whether this out-of-line block defines an overloaded operator.
    is_operator: bool,

    /// bare operator symbol token when `is_operator` is true.
    op_token: Option<String>,

    /// full body references queued once this out-of-line method becomes live.
    body_refs: BlockRefs,
}

/// stateless semantic reachability engine over extracted Tree-sitter `CodeBlock` items.
pub(super) struct SemanticResolver;

impl SemanticResolver {
    /// resolves reachable blocks, surviving class members, and macro seeds starting from
    /// entry roots and unconditional header directives.
    pub(super) fn resolve(
        blocks: &[CodeBlock],
        options: ShakeOptions,
        entry_body: Option<&str>,
    ) -> ResolveResult {
        let mut state = ResolverState::build(blocks, options, entry_body);
        state.run();
        state.finish()
    }
}

/// resolved target of a `namespace alias = target;` declaration.
#[derive(Clone)]
struct AliasEntry {
    /// block index of the `namespace_alias_definition`.
    block_idx: usize,

    /// target namespace path segments.
    target_ns: Vec<String>,
}

/// mutable index and worklist state used during a single fixed-point resolution pass.
struct ResolverState<'a> {
    /// all library and entry blocks indexed by position.
    blocks: &'a [CodeBlock],

    /// shaking configuration controlling `keep_entry` and `keep_methods`.
    options: ShakeOptions,

    /// lookup table from `(namespace_path, symbol_name)` to declaring block indices.
    sym_map: HashMap<(Vec<String>, String), Vec<usize>>,

    /// lookup table from `(namespace_path, type_name)` to type-declaring block indices.
    type_map: HashMap<(Vec<String>, String), Vec<usize>>,

    /// lookup table from `(namespace_path, concept_name)` to concept block indices.
    concept_map: HashMap<(Vec<String>, String), Vec<usize>>,

    /// lookup table from `(enclosing_namespace, alias_name)` to target namespace entries.
    alias_map: HashMap<(Vec<String>, String), Vec<AliasEntry>>,

    /// all `using namespace` directives recorded as `(enclosing_ns, target_ns, block_idx)`.
    using_dirs: Vec<(Vec<String>, Vec<String>, usize)>,

    /// out-of-line method blocks grouped by owning class/struct block index.
    out_methods: HashMap<usize, Vec<MethodBlock>>,

    /// resolved base class block indices for each derived class/struct block index.
    class_bases: HashMap<usize, Vec<usize>>,

    /// block indices of free overloaded operators (excluding out-of-line member operators).
    free_ops: Vec<usize>,

    /// block indices of explicit or partial template specializations.
    spec_blocks: Vec<usize>,

    /// block indices of `using namespace` directives for post-resolution survival filtering.
    dir_blocks: Vec<usize>,

    /// non-external local namespaces that contain at least one primary declaration.
    local_ns: HashSet<Vec<String>>,

    /// current set of surviving block indices.
    live_blocks: HashSet<usize>,

    /// blocks whose header or body references have already been queued for ingestion.
    ingested_blocks: HashSet<usize>,

    /// queue of `(source_block_idx, refs)` awaiting reference expansion.
    pending_refs: VecDeque<(usize, BlockRefs)>,

    /// surviving member indices per live struct/class block index.
    kept_members: HashMap<usize, HashSet<usize>>,

    /// kept out-of-line method block indices.
    kept_out: HashSet<usize>,

    /// all live member access names observed on `.field` / `->field` / `.*` / `->*`.
    live_members: HashSet<String>,

    /// member names explicitly targeted via `Class::member` or `&Class::member` per class block.
    qual_members: HashMap<usize, HashSet<String>>,

    /// unqualified value and type names referenced inside surviving methods of each class block.
    class_refs: HashMap<usize, HashSet<String>>,

    /// all operator symbol tokens observed in live code.
    live_ops: HashSet<String>,

    /// non-macro blocks considered unconditionally alive or already seeded.
    seeded_classes: Vec<usize>,

    /// `#define` macro names mapped to block indices eligible for feedback shaking.
    macro_map: HashMap<String, Vec<usize>>,

    /// accumulated identifier tokens from live blocks, kept members, and expanded macros.
    macro_seeds: HashSet<String>,

    /// `#define` block indices already activated and parsed into reachability.
    kept_macros: HashSet<usize>,

    /// `using ns::sym;` targets declared inside live header `#define` macro bodies.
    macro_aliases: HashMap<String, Vec<ScopedRef>>,

    /// lazily initialized Tree-sitter C++ parser for live macro replacement bodies.
    cpp_parser: Option<Parser>,
}

impl<'a> ResolverState<'a> {
    /// indexes all blocks by namespace, inline visibility, aliases, arity, and class ownership.
    fn build(blocks: &'a [CodeBlock], options: ShakeOptions, entry_body: Option<&str>) -> Self {
        let mut type_map: HashMap<(Vec<String>, String), Vec<usize>> = HashMap::new();
        let mut local_ns: HashSet<Vec<String>> = HashSet::new();

        for (idx, block) in blocks.iter().enumerate() {
            let non_spec = !matches!(
                block.kind,
                BlockKind::Specialization { .. }
                    | BlockKind::UsingDir { .. }
                    | BlockKind::MacroDef { .. }
                    | BlockKind::MacroUndef { .. }
                    | BlockKind::Directive
            );
            if non_spec && !Self::external_ns(&block.namespaces) {
                for prefix_len in 1..=block.namespaces.len() {
                    let prefix = block.namespaces[..prefix_len].to_vec();
                    if !prefix.iter().any(String::is_empty) {
                        local_ns.insert(prefix);
                    }
                }
            }

            if block.is_type {
                let ns_list = Self::ns_variants(&block.namespaces, &block.inline_mask);
                for ns_path in ns_list {
                    for sym in &block.defined_symbols {
                        type_map
                            .entry((ns_path.clone(), sym.clone()))
                            .or_default()
                            .push(idx);
                    }
                }
            }
        }

        let mut sym_map: HashMap<(Vec<String>, String), Vec<usize>> = HashMap::new();
        let mut concept_map: HashMap<(Vec<String>, String), Vec<usize>> = HashMap::new();
        let mut alias_map: HashMap<(Vec<String>, String), Vec<AliasEntry>> = HashMap::new();
        let mut using_dirs = Vec::new();
        let mut out_methods: HashMap<usize, Vec<MethodBlock>> = HashMap::new();
        let mut free_ops = Vec::new();
        let mut spec_blocks = Vec::new();
        let mut dir_blocks = Vec::new();
        let mut macro_map: HashMap<String, Vec<usize>> = HashMap::new();

        for (idx, block) in blocks.iter().enumerate() {
            let ns_list = Self::ns_variants(&block.namespaces, &block.inline_mask);
            match &block.kind {
                BlockKind::MacroDef { name } => {
                    if !(block.is_entry && options.keep_entry) {
                        macro_map.entry(name.clone()).or_default().push(idx);
                    }
                }
                BlockKind::MacroUndef { .. } => {}
                BlockKind::Directive => {}
                BlockKind::UsingDir { namespace } => {
                    for ns_path in &ns_list {
                        using_dirs.push((ns_path.clone(), namespace.clone(), idx));
                    }
                    dir_blocks.push(idx);
                }
                BlockKind::NamespaceAlias { alias, target } => {
                    for ns_path in &ns_list {
                        alias_map
                            .entry((ns_path.clone(), alias.clone()))
                            .or_default()
                            .push(AliasEntry {
                                block_idx: idx,
                                target_ns: target.clone(),
                            });
                    }
                }
                BlockKind::Concept { name } => {
                    for ns_path in &ns_list {
                        concept_map
                            .entry((ns_path.clone(), name.clone()))
                            .or_default()
                            .push(idx);
                        sym_map
                            .entry((ns_path.clone(), name.clone()))
                            .or_default()
                            .push(idx);
                    }
                }
                BlockKind::Specialization { .. } => {
                    spec_blocks.push(idx);
                }
                BlockKind::Operator {
                    token, body_refs, ..
                } => {
                    if let Some(owner) = &block.owner_type {
                        let owners = Self::lookup_type(&type_map, &block.namespaces, owner);
                        if !owners.is_empty() {
                            let target_owner = owners
                                .iter()
                                .copied()
                                .find(|&owner_idx| !blocks[owner_idx].members.is_empty())
                                .unwrap_or(owners[0]);
                            let method_name =
                                block.defined_symbols.first().cloned().unwrap_or_default();
                            out_methods
                                .entry(target_owner)
                                .or_default()
                                .push(MethodBlock {
                                    block_idx: idx,
                                    method_name,
                                    is_operator: true,
                                    op_token: token.clone(),
                                    body_refs: (**body_refs).clone(),
                                });
                            continue;
                        }
                    }
                    free_ops.push(idx);
                    for ns_path in &ns_list {
                        for sym in &block.defined_symbols {
                            sym_map
                                .entry((ns_path.clone(), sym.clone()))
                                .or_default()
                                .push(idx);
                        }
                    }
                }
                BlockKind::UsingDecl { alias, .. } => {
                    for ns_path in &ns_list {
                        sym_map
                            .entry((ns_path.clone(), alias.clone()))
                            .or_default()
                            .push(idx);
                    }
                }
                BlockKind::Regular => {
                    if let Some(owner) = &block.owner_type {
                        let owners = Self::lookup_type(&type_map, &block.namespaces, owner);
                        if !owners.is_empty() {
                            let target_owner = owners
                                .iter()
                                .copied()
                                .find(|&owner_idx| !blocks[owner_idx].members.is_empty())
                                .unwrap_or(owners[0]);
                            let method_name =
                                block.defined_symbols.first().cloned().unwrap_or_default();
                            out_methods
                                .entry(target_owner)
                                .or_default()
                                .push(MethodBlock {
                                    block_idx: idx,
                                    method_name,
                                    is_operator: false,
                                    op_token: None,
                                    body_refs: block.refs.clone(),
                                });
                            continue;
                        }
                        let mut full_ns = block.namespaces.clone();
                        full_ns.extend(owner.path.iter().cloned());
                        full_ns.push(owner.name.clone());
                        for sym in &block.defined_symbols {
                            sym_map
                                .entry((full_ns.clone(), sym.clone()))
                                .or_default()
                                .push(idx);
                        }
                        continue;
                    }
                    for ns_path in &ns_list {
                        for sym in &block.defined_symbols {
                            sym_map
                                .entry((ns_path.clone(), sym.clone()))
                                .or_default()
                                .push(idx);
                        }
                    }
                }
            }
        }

        let mut class_bases: HashMap<usize, Vec<usize>> = HashMap::new();
        for (idx, block) in blocks.iter().enumerate() {
            if block.base_types.is_empty() {
                continue;
            }
            let mut bases = Vec::new();
            for base_ref in &block.base_types {
                bases.extend(Self::lookup_type(&type_map, &block.namespaces, base_ref));
            }
            if !bases.is_empty() {
                class_bases.insert(idx, bases);
            }
        }

        let mut macro_seeds = HashSet::new();
        if let Some(body) = entry_body {
            BundleUtilities::extract_idents(body, &mut macro_seeds);
        }

        Self {
            blocks,
            options,
            sym_map,
            type_map,
            concept_map,
            alias_map,
            using_dirs,
            out_methods,
            class_bases,
            free_ops,
            spec_blocks,
            dir_blocks,
            local_ns,
            live_blocks: HashSet::new(),
            ingested_blocks: HashSet::new(),
            pending_refs: VecDeque::new(),
            kept_members: HashMap::new(),
            kept_out: HashSet::new(),
            live_members: HashSet::new(),
            qual_members: HashMap::new(),
            class_refs: HashMap::new(),
            live_ops: HashSet::new(),
            seeded_classes: Vec::new(),
            macro_map,
            macro_seeds,
            kept_macros: HashSet::new(),
            macro_aliases: HashMap::new(),
            cpp_parser: None,
        }
    }

    /// returns whether a namespace path belongs to an external standard or runtime library.
    fn external_ns(namespaces: &[String]) -> bool {
        namespaces
            .first()
            .is_some_and(|first| first == "std" || first.starts_with("__"))
    }

    /// generates lookup paths accounting for inline and anonymous namespaces.
    fn ns_variants(namespaces: &[String], inline_mask: &[bool]) -> Vec<Vec<String>> {
        let mut results = vec![Vec::new()];
        for (idx, seg) in namespaces.iter().enumerate() {
            let is_inline = inline_mask.get(idx).copied().unwrap_or(false) || seg.is_empty();
            if is_inline && results.len() < 16 {
                let mut extra = results.clone();
                for path in &mut results {
                    path.push(seg.clone());
                }
                results.append(&mut extra);
            } else {
                for path in &mut results {
                    path.push(seg.clone());
                }
            }
        }
        results.sort();
        results.dedup();
        results
    }

    /// resolves a `ScopedRef` strictly against declared type blocks along `enclosing`.
    fn lookup_type(
        type_map: &HashMap<(Vec<String>, String), Vec<usize>>,
        enclosing: &[String],
        target: &ScopedRef,
    ) -> Vec<usize> {
        let mut out = Vec::new();
        if target.rooted {
            if let Some(indices) = type_map.get(&(target.path.clone(), target.name.clone())) {
                out.extend(indices.iter().copied());
            }
            return out;
        }

        for prefix_len in (0..=enclosing.len()).rev() {
            let mut full = enclosing[..prefix_len].to_vec();
            full.extend(target.path.iter().cloned());
            if let Some(indices) = type_map.get(&(full, target.name.clone())) {
                out.extend(indices.iter().copied());
                break;
            }
        }
        out
    }

    /// seeds initial root blocks and iterates reachability until a fixed point is reached.
    fn run(&mut self) {
        for (idx, block) in self.blocks.iter().enumerate() {
            match &block.kind {
                BlockKind::Directive => self.mark_live(idx),
                BlockKind::MacroDef { .. }
                | BlockKind::MacroUndef { .. }
                | BlockKind::UsingDir { .. } => {}
                BlockKind::UsingDecl { .. } | BlockKind::NamespaceAlias { .. } => {
                    if block.is_entry && self.options.keep_entry {
                        self.mark_live(idx);
                    }
                }
                _ => {
                    if block.is_entry && (self.options.keep_entry || block.is_root) {
                        self.mark_live(idx);
                    }
                }
            }
        }

        loop {
            let mut changed = false;

            while let Some((src_idx, refs)) = self.pending_refs.pop_front() {
                changed = true;
                self.ingest_refs(src_idx, &refs);
            }

            if self.expand_classes() {
                changed = true;
            }
            if self.expand_operators() {
                changed = true;
            }
            if self.expand_specs() {
                changed = true;
            }
            if self.expand_macros() {
                changed = true;
            }

            if !changed && self.pending_refs.is_empty() {
                break;
            }
        }

        self.retain_usings();
    }

    /// marks block `idx` live and queues its header or body references for expansion.
    fn mark_live(&mut self, idx: usize) {
        let is_new = self.live_blocks.insert(idx);
        if !is_new || !self.ingested_blocks.insert(idx) {
            return;
        }
        self.seed_block(idx);
        let block = &self.blocks[idx];
        match &block.kind {
            BlockKind::Operator { body_refs, .. } => {
                self.pending_refs.push_back((idx, (**body_refs).clone()));
            }
            BlockKind::UsingDecl { .. }
            | BlockKind::UsingDir { .. }
            | BlockKind::NamespaceAlias { .. }
            | BlockKind::MacroDef { .. }
            | BlockKind::MacroUndef { .. } => {}
            _ => {
                if block.members.is_empty() {
                    self.pending_refs.push_back((idx, block.refs.clone()));
                } else {
                    self.seeded_classes.push(idx);
                    self.pending_refs.push_back((idx, block.refs.clone()));
                }
            }
        }
    }

    /// extracts identifier seeds from a newly live block (excluding unkept class members).
    fn seed_block(&mut self, idx: usize) {
        let block = &self.blocks[idx];
        if block.members.is_empty() {
            Self::collect_seeds(&block.refs, &mut self.macro_seeds);
            if let BlockKind::Operator { body_refs, .. } = &block.kind {
                Self::collect_seeds(body_refs, &mut self.macro_seeds);
            }
            BundleUtilities::extract_idents(&block.raw_text, &mut self.macro_seeds);
        } else {
            Self::collect_seeds(&block.refs, &mut self.macro_seeds);
            if let Some(brace_pos) = block.raw_text.find('{') {
                BundleUtilities::extract_idents(
                    &block.raw_text[..brace_pos],
                    &mut self.macro_seeds,
                );
            }
        }
    }

    /// activates referenced or reserved `#define` macros and feeds parsed body refs and
    /// `using` directives/declarations back into reachability.
    fn expand_macros(&mut self) -> bool {
        let mut candidates = Vec::new();
        for (idx, block) in self.blocks.iter().enumerate() {
            if block.is_entry && self.options.keep_entry {
                continue;
            }
            if matches!(block.kind, BlockKind::MacroDef { .. })
                && block.is_root
                && !self.kept_macros.contains(&idx)
            {
                candidates.push(idx);
            }
        }

        let seed_names: Vec<String> = self.macro_seeds.iter().cloned().collect();
        for name in seed_names {
            if let Some(indices) = self.macro_map.get(&name) {
                for &idx in indices {
                    if !self.kept_macros.contains(&idx) {
                        candidates.push(idx);
                    }
                }
            }
        }

        if candidates.is_empty() {
            return false;
        }
        candidates.sort_unstable();
        candidates.dedup();

        let mut changed = false;
        for macro_idx in candidates {
            if !self.kept_macros.insert(macro_idx) {
                continue;
            }
            changed = true;
            let macro_name = match &self.blocks[macro_idx].kind {
                BlockKind::MacroDef { name } => name.clone(),
                _ => continue,
            };
            let raw_text = self.blocks[macro_idx].raw_text.clone();
            let (param_set, body_text) = match Self::split_macro(&raw_text) {
                Some(parsed) => parsed,
                None => continue,
            };

            let mut raw_idents = HashSet::new();
            BundleUtilities::extract_idents(&body_text, &mut raw_idents);
            for ident in raw_idents {
                if !param_set.contains(&ident) && ident != macro_name {
                    self.macro_seeds.insert(ident);
                }
            }

            if body_text.trim().is_empty() {
                continue;
            }

            if self.cpp_parser.is_none() {
                let mut parser = Parser::new();
                if parser
                    .set_language(&tree_sitter_cpp::LANGUAGE.into())
                    .is_ok()
                {
                    self.cpp_parser = Some(parser);
                }
            }
            let parser = match self.cpp_parser.as_mut() {
                Some(parser) => parser,
                None => continue,
            };

            let body_bytes = body_text.as_bytes();
            let tree = match parser.parse(body_bytes, None) {
                Some(tree) => tree,
                None => continue,
            };

            let root = tree.root_node();
            let mut body_refs = ScopeWalker::collect_body(root, body_bytes);
            body_refs.value_refs.retain(|val_ref| {
                !(val_ref.target.path.is_empty()
                    && !val_ref.target.rooted
                    && (param_set.contains(&val_ref.target.name)
                        || val_ref.target.name == macro_name))
            });
            body_refs.type_refs.retain(|type_ref| {
                !(type_ref.path.is_empty()
                    && !type_ref.rooted
                    && (param_set.contains(&type_ref.name) || type_ref.name == macro_name))
            });

            self.collect_usings(root, body_bytes, macro_idx);
            Self::collect_seeds(&body_refs, &mut self.macro_seeds);
            self.pending_refs.push_back((macro_idx, body_refs));
        }

        changed
    }

    /// extracts parameter names and joined replacement body text from a `#define` directive.
    fn split_macro(raw_text: &str) -> Option<(HashSet<String>, String)> {
        let joined = raw_text.replace("\\\r\n", "").replace("\\\n", "");
        let clean = strip_comments(&joined);
        let trimmed = clean.trim_start();
        let after_hash = trimmed.strip_prefix('#')?.trim_start_matches([' ', '\t']);
        let after_kw = after_hash
            .strip_prefix("define")?
            .trim_start_matches([' ', '\t']);
        let name_len = after_kw
            .find(|character: char| !LexUtil::is_ident(character))
            .unwrap_or(after_kw.len());
        if name_len == 0 {
            return None;
        }
        let after_name = &after_kw[name_len..];
        if !after_name.starts_with('(') {
            return Some((HashSet::new(), after_name.trim().to_string()));
        }

        let param_rest = &after_name[1..];
        let close_pos = param_rest.find(')')?;
        let param_slice = &param_rest[..close_pos];
        let body_slice = param_rest[close_pos + 1..].trim().to_string();

        let mut params = HashSet::new();
        if param_slice.contains("...") {
            params.insert(String::from("__VA_ARGS__"));
        }
        let mut current = String::new();
        for character in param_slice.chars() {
            if LexUtil::is_ident(character) {
                current.push(character);
            } else if !current.is_empty() {
                params.insert(current.clone());
                current.clear();
            }
        }
        if !current.is_empty() {
            params.insert(current);
        }
        Some((params, body_slice))
    }

    /// extracts `using namespace` directives and `using` declarations from a parsed macro body.
    fn collect_usings(&mut self, node: Node, body_bytes: &[u8], macro_idx: usize) {
        if node.kind() == "using_declaration" {
            if let Some(using_kind) = BundleUtilities::parse_using(node, body_bytes) {
                match using_kind {
                    UsingKind::Directive { namespace } => {
                        self.using_dirs.push((Vec::new(), namespace, macro_idx));
                    }
                    UsingKind::Declaration { alias, target } => {
                        self.macro_aliases.entry(alias).or_default().push(target);
                    }
                }
            }
            return;
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if !matches!(
                child.kind(),
                "compound_statement" | "field_declaration_list"
            ) {
                self.collect_usings(child, body_bytes, macro_idx);
            }
        }
    }

    /// processes a `BlockRefs` bundle originating at `src_idx` across all four channels.
    fn ingest_refs(&mut self, src_idx: usize, refs: &BlockRefs) {
        Self::collect_seeds(refs, &mut self.macro_seeds);
        for op in &refs.operator_tokens {
            self.live_ops.insert(op.clone());
        }
        for member in &refs.member_refs {
            self.live_members.insert(member.clone());
        }
        for type_ref in &refs.type_refs {
            self.resolve_scoped(src_idx, type_ref, None, true);
        }
        for val_ref in &refs.value_refs {
            self.resolve_scoped(src_idx, &val_ref.target, val_ref.arity, false);
        }
    }

    /// resolves `target` from `src_idx`'s enclosing namespace and active `using` directives.
    fn resolve_scoped(
        &mut self,
        src_idx: usize,
        target: &ScopedRef,
        arity: Option<usize>,
        is_type: bool,
    ) {
        let enclosing = &self.blocks[src_idx].namespaces;

        if target.rooted {
            let mut paths = vec![target.path.clone()];
            if !target.path.is_empty() {
                paths.extend(self.expand_alias(&[], &target.path));
            }
            self.activate_paths(&paths, &target.name, arity, is_type);
            self.activate_qual(&[], target);
            return;
        }

        if !target.path.is_empty() {
            let mut paths = Vec::new();
            for prefix_len in (0..=enclosing.len()).rev() {
                let prefix = &enclosing[..prefix_len];
                let mut direct = prefix.to_vec();
                direct.extend(target.path.iter().cloned());
                paths.push(direct);
                paths.extend(self.expand_alias(prefix, &target.path));
            }
            self.activate_paths(&paths, &target.name, arity, is_type);
            self.activate_qual(enclosing, target);
            return;
        }

        let mut paths = Vec::new();
        for prefix_len in (0..=enclosing.len()).rev() {
            paths.push(enclosing[..prefix_len].to_vec());
        }
        for (dir_enclosing, dir_target, _) in &self.using_dirs {
            if enclosing.starts_with(dir_enclosing) {
                paths.push(dir_target.clone());
                if !dir_enclosing.is_empty() {
                    let mut nested = dir_enclosing.clone();
                    nested.extend(dir_target.iter().cloned());
                    paths.push(nested);
                }
            }
        }
        self.activate_paths(&paths, &target.name, arity, is_type);
        if let Some(alias_targets) = self.macro_aliases.get(&target.name).cloned() {
            for alias_target in alias_targets {
                let self_ref = alias_target.path.is_empty()
                    && !alias_target.rooted
                    && alias_target.name == target.name;
                if !self_ref {
                    self.resolve_scoped(src_idx, &alias_target, arity, is_type);
                }
            }
        }
    }

    /// expands any namespace alias matching `path[0]` visible at `prefix` and marks the alias
    /// block live when used.
    fn expand_alias(&mut self, prefix: &[String], path: &[String]) -> Vec<Vec<String>> {
        let first = match path.first() {
            Some(first) => first,
            None => return Vec::new(),
        };
        let mut expanded = Vec::new();
        if let Some(entries) = self
            .alias_map
            .get(&(prefix.to_vec(), first.clone()))
            .cloned()
        {
            for entry in entries {
                self.mark_live(entry.block_idx);
                let mut resolved = entry.target_ns.clone();
                resolved.extend(path[1..].iter().cloned());
                expanded.push(resolved);
                if !prefix.is_empty() {
                    let mut prefixed = prefix.to_vec();
                    prefixed.extend(entry.target_ns);
                    prefixed.extend(path[1..].iter().cloned());
                    expanded.push(prefixed);
                }
            }
        }
        expanded
    }

    /// activates matching symbol or concept declarations across candidate namespace `paths`.
    fn activate_paths(
        &mut self,
        paths: &[Vec<String>],
        name: &str,
        arity: Option<usize>,
        is_type: bool,
    ) {
        for ns_path in paths {
            if let Some(concept_indices) = self
                .concept_map
                .get(&(ns_path.clone(), name.to_string()))
                .cloned()
            {
                for idx in concept_indices {
                    self.mark_live(idx);
                }
            }

            if let Some(indices) = self
                .sym_map
                .get(&(ns_path.clone(), name.to_string()))
                .cloned()
            {
                for idx in indices {
                    self.activate_candidate(idx, arity, is_type);
                }
            }
        }
    }

    /// activates one candidate block respecting overload `ArityRange` and `using` declaration
    /// forwarding.
    fn activate_candidate(&mut self, idx: usize, arity: Option<usize>, is_type: bool) {
        let block = &self.blocks[idx];
        match &block.kind {
            BlockKind::UsingDecl { target, .. } => {
                self.mark_live(idx);
                let forward_arity = if is_type { None } else { arity };
                let target_clone = target.clone();
                self.resolve_scoped(idx, &target_clone, forward_arity, is_type);
            }
            BlockKind::Regular => {
                if let (Some(call_arity), Some(range)) = (arity, block.arity)
                    && !Self::arity_matches(range, call_arity)
                {
                    return;
                }
                self.mark_live(idx);
            }
            _ => self.mark_live(idx),
        }
    }

    /// checks whether `call_arity` satisfies `range`.
    fn arity_matches(range: ArityRange, call_arity: usize) -> bool {
        range.matches(call_arity)
    }

    /// handles qualified references whose prefix names a declared class, struct, or enum
    /// (such as `Point::static_fn`, `&Class::method`, or `ns::Color::Red`), marking the type
    /// live and recording the leaf as a targeted class member.
    fn activate_qual(&mut self, enclosing: &[String], target: &ScopedRef) {
        if target.path.is_empty() {
            return;
        }

        for split in 1..=target.path.len() {
            let type_name = &target.path[split - 1];
            let type_path = target.path[..split - 1].to_vec();
            let type_ref = ScopedRef::new(type_path.clone(), type_name, target.rooted);
            let mut type_indices = Vec::new();
            if target.rooted {
                type_indices.extend(Self::lookup_type(&self.type_map, &[], &type_ref));
            } else {
                type_indices.extend(Self::lookup_type(&self.type_map, enclosing, &type_ref));
            }

            if !type_path.is_empty() {
                for prefix_len in (0..=enclosing.len()).rev() {
                    let prefix = &enclosing[..prefix_len];
                    for expanded in self.expand_alias(prefix, &type_path) {
                        let alias_ref = ScopedRef::new(expanded, type_name, false);
                        type_indices.extend(Self::lookup_type(&self.type_map, &[], &alias_ref));
                    }
                }
            }

            for type_idx in type_indices {
                self.mark_live(type_idx);
                if split == target.path.len() {
                    self.qual_members
                        .entry(type_idx)
                        .or_default()
                        .insert(target.name.clone());
                } else {
                    self.qual_members
                        .entry(type_idx)
                        .or_default()
                        .insert(target.path[split].clone());
                }
            }
        }
    }

    /// expands retained members inside live struct/class blocks and out-of-line methods, queuing
    /// `body_refs` only for surviving members.
    fn expand_classes(&mut self) -> bool {
        let mut changed = false;
        let classes = self.seeded_classes.clone();
        for class_idx in classes {
            let member_count = self.blocks[class_idx].members.len();
            let mut newly_kept = Vec::new();

            for m_idx in 0..member_count {
                if self
                    .kept_members
                    .get(&class_idx)
                    .is_some_and(|set| set.contains(&m_idx))
                {
                    continue;
                }
                if self.keep_member(class_idx, m_idx) {
                    newly_kept.push(m_idx);
                }
            }

            for m_idx in newly_kept {
                changed = true;
                self.kept_members
                    .entry(class_idx)
                    .or_default()
                    .insert(m_idx);
                let sig_refs = self.blocks[class_idx].members[m_idx].refs.clone();
                let body_refs = self.blocks[class_idx].members[m_idx].body_refs.clone();
                Self::collect_seeds(&body_refs, &mut self.macro_seeds);
                let rel_start = self.blocks[class_idx].members[m_idx]
                    .start
                    .saturating_sub(self.blocks[class_idx].block_start);
                let rel_end = self.blocks[class_idx].members[m_idx]
                    .end
                    .saturating_sub(self.blocks[class_idx].block_start)
                    .min(self.blocks[class_idx].raw_text.len());
                if rel_start <= rel_end {
                    BundleUtilities::extract_idents(
                        &self.blocks[class_idx].raw_text[rel_start..rel_end],
                        &mut self.macro_seeds,
                    );
                }
                self.record_classrefs(class_idx, &sig_refs);
                self.record_classrefs(class_idx, &body_refs);
                self.pending_refs.push_back((class_idx, sig_refs));
                self.pending_refs.push_back((class_idx, body_refs));
            }

            if let Some(methods) = self.out_methods.get(&class_idx) {
                let mut new_out = Vec::new();
                for (pos, method) in methods.iter().enumerate() {
                    if self.kept_out.contains(&method.block_idx) {
                        continue;
                    }
                    if self.keep_out(class_idx, pos) {
                        new_out.push((method.block_idx, method.body_refs.clone()));
                    }
                }
                for (block_idx, body_refs) in new_out {
                    changed = true;
                    self.kept_out.insert(block_idx);
                    self.live_blocks.insert(block_idx);
                    self.ingested_blocks.insert(block_idx);
                    self.seed_block(block_idx);
                    self.record_classrefs(class_idx, &body_refs);
                    self.pending_refs.push_back((block_idx, body_refs));
                }
            }
        }
        changed
    }

    /// records unqualified references made inside surviving methods of `class_idx` for
    /// same-class and base-class method retention.
    fn record_classrefs(&mut self, class_idx: usize, refs: &BlockRefs) {
        let entry = self.class_refs.entry(class_idx).or_default();
        for type_ref in &refs.type_refs {
            if type_ref.path.is_empty() && !type_ref.rooted {
                entry.insert(type_ref.name.clone());
            }
        }
        for val_ref in &refs.value_refs {
            if val_ref.target.path.is_empty() && !val_ref.target.rooted {
                entry.insert(val_ref.target.name.clone());
            }
        }
        for member in &refs.member_refs {
            entry.insert(member.clone());
        }
    }

    /// determines whether member `m_idx` inside live class `class_idx` must be retained.
    fn keep_member(&self, class_idx: usize, m_idx: usize) -> bool {
        if self.options.keep_methods {
            return true;
        }
        let member = &self.blocks[class_idx].members[m_idx];
        if member.is_special || member.is_virtual || member.is_protocol {
            return true;
        }
        if member.is_operator {
            return self.op_kept(
                class_idx,
                member.op_token.as_deref(),
                member.name.as_deref(),
            );
        }
        if member.is_method {
            let name = match &member.name {
                Some(name) => name.as_str(),
                None => return true,
            };
            return self.method_referenced(class_idx, name);
        }

        let name = match &member.name {
            Some(name) => name.as_str(),
            None => return true,
        };
        if TRAIT_TYPES.contains(&name) {
            return true;
        }
        if self
            .qual_members
            .get(&class_idx)
            .is_some_and(|set| set.contains(name))
        {
            return true;
        }
        if self.live_members.contains(name) {
            return true;
        }
        self.class_refs
            .get(&class_idx)
            .is_some_and(|set| set.contains(name))
    }

    /// determines whether out-of-line method `pos` on `class_idx` must be retained.
    fn keep_out(&self, class_idx: usize, pos: usize) -> bool {
        if self.options.keep_methods {
            return true;
        }
        let method = &self.out_methods[&class_idx][pos];
        if method.is_operator {
            return self.op_kept(
                class_idx,
                method.op_token.as_deref(),
                Some(method.method_name.as_str()),
            );
        }
        let class_name = self.blocks[class_idx]
            .defined_symbols
            .first()
            .map(String::as_str);
        if Some(method.method_name.as_str()) == class_name
            || method.method_name.starts_with('~')
            || BundleUtilities::is_protocol(&method.method_name)
        {
            return true;
        }
        self.method_referenced(class_idx, &method.method_name)
    }

    /// checks whether an overloaded member/out-of-line operator is needed by live tokens,
    /// STL implicit protocols, or explicit `operator...` calls.
    fn op_kept(&self, class_idx: usize, op_token: Option<&str>, name: Option<&str>) -> bool {
        if let Some(token) = op_token
            && (STL_OPS.contains(&token) || self.live_ops.contains(token))
        {
            return true;
        }
        if let Some(op_name) = name {
            if self.live_members.contains(op_name)
                || self
                    .qual_members
                    .get(&class_idx)
                    .is_some_and(|set| set.contains(op_name))
            {
                return true;
            }
            for val_ref in &self.blocks[class_idx].refs.value_refs {
                if val_ref.target.name == op_name {
                    return true;
                }
            }
        }
        false
    }

    /// checks whether method `name` on `class_idx` is accessed via member channels, qualified
    /// member pointers, or unqualified calls in surviving methods of `class_idx` or derived classes.
    fn method_referenced(&self, class_idx: usize, name: &str) -> bool {
        if self.live_members.contains(name) {
            return true;
        }
        if self
            .qual_members
            .get(&class_idx)
            .is_some_and(|set| set.contains(name))
        {
            return true;
        }
        if self
            .class_refs
            .get(&class_idx)
            .is_some_and(|set| set.contains(name))
        {
            return true;
        }
        for (derived_idx, bases) in &self.class_bases {
            if bases.contains(&class_idx)
                && self
                    .class_refs
                    .get(derived_idx)
                    .is_some_and(|set| set.contains(name))
            {
                return true;
            }
        }
        false
    }

    /// activates free overloaded operators whose signature references at least one live library
    /// type and whose token is observed in live code or belongs to `STL_OPS`.
    fn expand_operators(&mut self) -> bool {
        let mut newly_live = Vec::new();
        for &op_idx in &self.free_ops {
            if self.live_blocks.contains(&op_idx) {
                continue;
            }
            let (token, sig_refs) = match &self.blocks[op_idx].kind {
                BlockKind::Operator {
                    token, sig_refs, ..
                } => (token.as_deref(), sig_refs),
                _ => continue,
            };

            let op_active =
                token.is_some_and(|sym| STL_OPS.contains(&sym) || self.live_ops.contains(sym));
            if !op_active {
                continue;
            }

            let sig_live = sig_refs
                .type_refs
                .iter()
                .any(|type_ref| self.live_type(op_idx, type_ref, 0));
            if sig_live {
                newly_live.push(op_idx);
            }
        }

        let changed = !newly_live.is_empty();
        for op_idx in newly_live {
            self.mark_live(op_idx);
        }
        changed
    }

    /// checks whether `type_ref` from `src_idx` resolves to an already-live library type block.
    fn live_type(&self, src_idx: usize, type_ref: &ScopedRef, depth: usize) -> bool {
        if depth > 4 {
            return false;
        }
        let enclosing = &self.blocks[src_idx].namespaces;
        if type_ref.rooted {
            let direct = Self::lookup_type(&self.type_map, &[], type_ref);
            if direct.iter().any(|idx| self.live_blocks.contains(idx)) {
                return true;
            }
            return self.using_type(&[], type_ref, depth);
        }

        let direct = Self::lookup_type(&self.type_map, enclosing, type_ref);
        if direct.iter().any(|idx| self.live_blocks.contains(idx)) {
            return true;
        }
        if self.using_type(enclosing, type_ref, depth) {
            return true;
        }

        if !type_ref.path.is_empty()
            && let Some(first) = type_ref.path.first()
        {
            for prefix_len in (0..=enclosing.len()).rev() {
                let prefix = enclosing[..prefix_len].to_vec();
                if let Some(entries) = self.alias_map.get(&(prefix, first.clone())) {
                    for entry in entries {
                        let mut full = entry.target_ns.clone();
                        full.extend(type_ref.path[1..].iter().cloned());
                        let alias_ref = ScopedRef::new(full, &type_ref.name, false);
                        let matched = Self::lookup_type(&self.type_map, &[], &alias_ref);
                        if matched.iter().any(|idx| self.live_blocks.contains(idx)) {
                            return true;
                        }
                    }
                }
            }
        }

        if type_ref.path.is_empty() {
            for (dir_enclosing, dir_target, _) in &self.using_dirs {
                if enclosing.starts_with(dir_enclosing) {
                    let via_using = ScopedRef::new(dir_target.clone(), &type_ref.name, false);
                    let matched = Self::lookup_type(&self.type_map, &[], &via_using);
                    if matched.iter().any(|idx| self.live_blocks.contains(idx)) {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// checks whether `type_ref` resolves via a `using ns::Type;` declaration to a live type.
    fn using_type(&self, enclosing: &[String], type_ref: &ScopedRef, depth: usize) -> bool {
        for prefix_len in (0..=enclosing.len()).rev() {
            let mut full = enclosing[..prefix_len].to_vec();
            full.extend(type_ref.path.iter().cloned());
            if let Some(indices) = self.sym_map.get(&(full, type_ref.name.clone())) {
                for &idx in indices {
                    let BlockKind::UsingDecl { target, .. } = &self.blocks[idx].kind else {
                        continue;
                    };
                    if self.live_type(idx, target, depth + 1) {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// activates explicit or partial template specializations when their primary template is live
    /// (with no dead library type args) or when any live library type appears in `arg_types`.
    fn expand_specs(&mut self) -> bool {
        let mut newly_live = Vec::new();
        for &spec_idx in &self.spec_blocks {
            if self.live_blocks.contains(&spec_idx) {
                continue;
            }
            let (primary, arg_types) = match &self.blocks[spec_idx].kind {
                BlockKind::Specialization { primary, arg_types } => (primary, arg_types),
                _ => continue,
            };

            let has_arg = arg_types.iter().any(|arg| self.live_type(spec_idx, arg, 0));

            let primary_live = self.live_symbol(spec_idx, primary);
            let args_ok = arg_types.iter().all(|arg| {
                let candidates =
                    Self::lookup_type(&self.type_map, &self.blocks[spec_idx].namespaces, arg);
                candidates.is_empty() || candidates.iter().any(|idx| self.live_blocks.contains(idx))
            });

            if has_arg || (primary_live && args_ok) {
                newly_live.push(spec_idx);
            }
        }

        let changed = !newly_live.is_empty();
        for spec_idx in newly_live {
            self.mark_live(spec_idx);
        }
        changed
    }

    /// checks whether `target` resolves to at least one currently live block.
    fn live_symbol(&self, src_idx: usize, target: &ScopedRef) -> bool {
        let enclosing = &self.blocks[src_idx].namespaces;
        if target.rooted {
            return self
                .sym_map
                .get(&(target.path.clone(), target.name.clone()))
                .is_some_and(|list| list.iter().any(|idx| self.live_blocks.contains(idx)));
        }
        for prefix_len in (0..=enclosing.len()).rev() {
            let mut full = enclosing[..prefix_len].to_vec();
            full.extend(target.path.iter().cloned());
            if self
                .sym_map
                .get(&(full, target.name.clone()))
                .is_some_and(|list| list.iter().any(|idx| self.live_blocks.contains(idx)))
            {
                return true;
            }
        }
        false
    }

    /// retains `using namespace ns;` directives when `ns` is external or has at least one live
    /// declaration under `ns`.
    fn retain_usings(&mut self) {
        let dir_list = self.dir_blocks.clone();
        for dir_idx in dir_list {
            let block = &self.blocks[dir_idx];
            let target_ns = match &block.kind {
                BlockKind::UsingDir { namespace } => namespace,
                _ => continue,
            };

            let mut full_target = block.namespaces.clone();
            full_target.extend(target_ns.iter().cloned());

            let external =
                !self.local_ns.contains(target_ns) && !self.local_ns.contains(&full_target);
            if external {
                self.live_blocks.insert(dir_idx);
                continue;
            }

            let has_live = self.live_blocks.iter().any(|&live_idx| {
                let live = &self.blocks[live_idx];
                !matches!(live.kind, BlockKind::UsingDir { .. })
                    && (live.namespaces.starts_with(target_ns)
                        || (!full_target.is_empty() && live.namespaces.starts_with(&full_target)))
            });
            if has_live {
                self.live_blocks.insert(dir_idx);
            }
        }
    }

    /// collects `macro_seeds` from all surviving blocks and kept class members and builds the
    /// final `ResolveResult`.
    fn finish(self) -> ResolveResult {
        let mut macro_seeds = self.macro_seeds;
        for &idx in &self.live_blocks {
            let block = &self.blocks[idx];
            if block.members.is_empty() {
                Self::collect_seeds(&block.refs, &mut macro_seeds);
                if let BlockKind::Operator { body_refs, .. } = &block.kind {
                    Self::collect_seeds(body_refs, &mut macro_seeds);
                }
                BundleUtilities::extract_idents(&block.raw_text, &mut macro_seeds);
            } else {
                Self::collect_seeds(&block.refs, &mut macro_seeds);
                if let Some(kept_set) = self.kept_members.get(&idx) {
                    for &m_idx in kept_set {
                        let member = &block.members[m_idx];
                        Self::collect_seeds(&member.body_refs, &mut macro_seeds);
                        let rel_start = member.start.saturating_sub(block.block_start);
                        let rel_end = member
                            .end
                            .saturating_sub(block.block_start)
                            .min(block.raw_text.len());
                        if rel_start <= rel_end {
                            BundleUtilities::extract_idents(
                                &block.raw_text[rel_start..rel_end],
                                &mut macro_seeds,
                            );
                        }
                    }
                }
                if let Some(brace_pos) = block.raw_text.find('{') {
                    BundleUtilities::extract_idents(&block.raw_text[..brace_pos], &mut macro_seeds);
                }
            }
        }

        ResolveResult {
            live_blocks: self.live_blocks,
            kept_members: self.kept_members,
            macro_seeds,
        }
    }

    /// inserts all identifier names from a `BlockRefs` into `seeds`.
    fn collect_seeds(refs: &BlockRefs, seeds: &mut HashSet<String>) {
        for type_ref in &refs.type_refs {
            for seg in &type_ref.path {
                seeds.insert(seg.clone());
            }
            seeds.insert(type_ref.name.clone());
        }
        for val_ref in &refs.value_refs {
            for seg in &val_ref.target.path {
                seeds.insert(seg.clone());
            }
            seeds.insert(val_ref.target.name.clone());
        }
        for member in &refs.member_refs {
            seeds.insert(member.clone());
        }
    }
}
