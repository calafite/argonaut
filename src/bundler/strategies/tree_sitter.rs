// author: Walter Linhares
// created: 2026-06-23
// modified: 2026-12-20

use super::super::*;
use super::BundleStrategy;
use crate::bundler::comment::strip_comments;
use crate::bundler::includes::IncludeEntry;
use crate::bundler::lexer::LexUtil;
use crate::bundler::local_strip::LocalStripper;
use crate::bundler::macros::{MacroBlock, MacroShaker};
use crate::bundler::options::ShakeOptions;
use crate::bundler::resolver::{Resolver, parse_include};
use anyhow::{Context, Result};
use ast::ArityRange;
pub(crate) use ast::{BlockKind, MemberSpan};
pub(crate) use resolve::ResolveResult;
use resolve::SemanticResolver;
use scope::{BlockRefs, ScopeWalker, ScopedRef, ValueRef};
pub(crate) use slice::{AssemblyInput, SourceSlicer};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use tree_sitter::{Node, Parser};

mod ast;
mod resolve;
mod scope;
mod slice;

/// top-level declaration or preprocessor directive extracted from an included header or entry.
#[derive(Debug, Clone)]
pub(crate) struct CodeBlock {
    /// canonical path of the header or entry file containing this block.
    pub source_file: PathBuf,

    /// whether this block originated in the entry translation unit.
    pub is_entry: bool,

    /// whether this entry block is an unconditional reachability root.
    pub is_root: bool,

    /// enclosing namespace stack at the point where this block was declared.
    pub namespaces: Vec<String>,

    /// per-segment `inline` namespace flags aligned with `namespaces`.
    pub inline_mask: Vec<bool>,

    /// symbols defined by this block that can satisfy dependencies of other blocks.
    pub defined_symbols: Vec<String>,

    /// whether this block declares a type (`struct`, `class`, `enum`, `union`, `typedef`, alias).
    pub is_type: bool,

    /// syntactic parameter count interval when this block declares a function or template.
    pub arity: Option<ArityRange>,

    /// owning type qualifier for out-of-line method declarations (`Point::print_debug`).
    pub owner_type: Option<ScopedRef>,

    /// base-class `ScopedRef` targets when this block defines a class or struct.
    pub base_types: Vec<ScopedRef>,

    /// semantic classification of this block.
    pub kind: BlockKind,

    /// four-channel references extracted for this block (header-only for classes with members).
    pub refs: BlockRefs,

    /// intra-class member spans and metadata when this block defines a class or struct.
    pub members: Vec<MemberSpan>,

    /// byte offset of `raw_text` start inside the parsed source buffer.
    pub block_start: usize,

    /// source slice of the declaration or directive including any trailing semicolon.
    pub raw_text: String,
}

/// extracted translation unit buffers, blocks, and includes shared with hybrid Clang bundling.
pub(crate) struct ExtractedUnit {
    /// all extracted blocks from local headers and the entry file.
    pub blocks: Vec<CodeBlock>,

    /// unresolved system include directives with file provenance.
    pub system_includes: Vec<IncludeEntry>,

    /// canonical path of the entry translation unit.
    pub entry_path: PathBuf,

    /// comment-stripped entry body with `#include` directives removed.
    pub entry_body: String,

    /// canonical file path mapped to exact parsed buffer (stripped if `strip_local` is set).
    pub file_buffers: HashMap<PathBuf, Vec<u8>>,

    /// whether pre-parse `--strip-local` modified the entry file or any local header.
    pub any_stripped: bool,

    /// canonical paths of the entry file and all transitive local headers.
    pub local_files: HashSet<PathBuf>,
}

/// bundles C++ translation units using Tree-sitter AST parsing and semantic reachability
/// across included library headers and entry-file declarations.
pub struct TreeSitterShaker {
    /// canonical paths of headers already parsed so diamond includes are processed once.
    visited_files: HashSet<PathBuf>,

    /// unresolved system targets collected alongside provenance and conditional context.
    system_includes: Vec<IncludeEntry>,

    /// ordered top-level blocks collected from local headers and optionally the entry file.
    blocks: Vec<CodeBlock>,

    /// dead-code elimination scope flags controlling local stripping, entry/method shaking,
    /// and include deduplication.
    options: ShakeOptions,

    /// parsed source buffers keyed by canonical file path when extracting for Clang.
    file_buffers: HashMap<PathBuf, Vec<u8>>,

    /// whether `--strip-local` modified any parsed source file during extraction.
    any_stripped: bool,
}

/// traversal state passed across AST block extraction calls.
struct ExtractCtx<'a> {
    /// UTF-8 source buffer being traversed.
    source: &'a [u8],
    /// include resolver for local header dependencies.
    resolver: &'a Resolver,
    /// canonical path of the file being extracted.
    full_path: &'a Path,
    /// reusable Tree-sitter parser for included headers.
    parser: &'a mut Parser,
    /// active enclosing namespace stack.
    current_ns: Vec<String>,
    /// per-segment `inline` namespace flags matching `current_ns`.
    inline_mask: Vec<bool>,
    /// whether extraction is running on the entry translation unit.
    is_entry: bool,
}

/// supplies an empty starting state for tree-based bundling.
impl Default for TreeSitterShaker {
    /// creates a fresh shaker with no collected headers or declarations.
    fn default() -> Self {
        Self::new()
    }
}

impl TreeSitterShaker {
    /// creates an empty tree-sitter shaker instance with default shake options.
    pub fn new() -> Self {
        Self::with_options(ShakeOptions::default())
    }

    /// creates an empty tree-sitter shaker instance configured with `options`.
    pub fn with_options(options: ShakeOptions) -> Self {
        Self {
            visited_files: HashSet::new(),
            system_includes: Vec::new(),
            blocks: Vec::new(),
            options,
            file_buffers: HashMap::new(),
            any_stripped: false,
        }
    }

    /// parses file with Tree-sitter and extracts its top-level blocks and transitive includes.
    fn collect_header(
        &mut self,
        file: &Path,
        resolver: &Resolver,
        parser: &mut Parser,
    ) -> Result<()> {
        let full_path = file.canonicalize().unwrap_or_else(|_| file.to_path_buf());
        if !self.visited_files.insert(full_path.clone()) {
            return Ok(());
        }

        let raw_bytes = match fs::read(&full_path) {
            Ok(bytes) => bytes,
            Err(err) => {
                let read_err = || format!("Failed to read header: {}", full_path.display());
                return Err(err).with_context(read_err);
            }
        };

        let source = if self.options.strip_local {
            let raw_text = String::from_utf8_lossy(&raw_bytes);
            let stripped = LocalStripper::strip_local(&raw_text).into_bytes();
            if stripped != raw_bytes {
                self.any_stripped = true;
            }
            stripped
        } else {
            raw_bytes
        };

        self.file_buffers.insert(full_path.clone(), source.clone());

        let tree = parser
            .parse(&source, None)
            .context("Tree sitter failed to build syntax tree")?;
        let mut ctx = ExtractCtx {
            source: &source,
            resolver,
            full_path: &full_path,
            parser,
            current_ns: Vec::new(),
            inline_mask: Vec::new(),
            is_entry: false,
        };
        self.extract_blocks(tree.root_node(), &mut ctx)?;
        Ok(())
    }

    /// walks the named children of node and extracts declarations, namespaces, and includes.
    fn extract_blocks(&mut self, node: Node, ctx: &mut ExtractCtx<'_>) -> Result<()> {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if !child.is_named() || child.kind() == "comment" {
                continue;
            }
            self.extract_child(child, ctx)?;
        }

        Ok(())
    }

    /// processes a single named non-comment AST child, descending into namespaces and
    /// include guards or records a semantic `CodeBlock`.
    fn extract_child(&mut self, child: Node, ctx: &mut ExtractCtx<'_>) -> Result<()> {
        let kind = child.kind();
        if kind == "namespace_definition" {
            let (segs, mask) = BundleUtilities::namespace_path(child, ctx.source);
            let pushed = segs.len();
            if let Some(body) = child.child_by_field_name("body") {
                ctx.current_ns.extend(segs);
                ctx.inline_mask.extend(mask);
                self.extract_blocks(body, ctx)?;
                for _ in 0..pushed {
                    ctx.current_ns.pop();
                    ctx.inline_mask.pop();
                }
            }

            return Ok(());
        }

        let guard_def = if kind == "preproc_ifdef" {
            BundleUtilities::include_guard(child, ctx.source)
        } else {
            None
        };
        if let Some(guard_def) = guard_def {
            let guard_id = child.child_by_field_name("name").map(|node| node.id());

            let mut inner_cursor = child.walk();
            for inner in child.children(&mut inner_cursor) {
                if !inner.is_named() || inner.kind() == "comment" {
                    continue;
                }

                if guard_id == Some(inner.id()) || inner.id() == guard_def.id() {
                    continue;
                }
                self.extract_child(inner, ctx)?;
            }

            return Ok(());
        }

        let mut end_byte = child.end_byte();

        let mut next_node = child.next_sibling();
        while let Some(sibling) = next_node {
            if !sibling.is_named() && sibling.kind() == ";" {
                end_byte = sibling.end_byte();
                next_node = sibling.next_sibling();
            } else {
                break;
            }
        }

        let raw_slice =
            std::str::from_utf8(&ctx.source[child.start_byte()..end_byte]).unwrap_or_default();
        let lead_trim = raw_slice.len() - raw_slice.trim_start().len();
        let block_start = child.start_byte() + lead_trim;
        let block_text = raw_slice.trim();
        if block_text.starts_with("#pragma once") {
            return Ok(());
        }

        if let Some(include) = parse_include(block_text) {
            if !ctx.is_entry {
                if let Some(resolved) = ctx.resolver.resolve(&include, ctx.full_path) {
                    self.collect_header(&resolved, ctx.resolver, ctx.parser)?;
                } else {
                    let formatted =
                        BundleUtilities::format_include(&include.path, include.is_quote);
                    self.system_includes.push(IncludeEntry {
                        header: formatted,
                        source_file: ctx.full_path.to_path_buf(),
                        conditional: false,
                    });
                }
            }

            return Ok(());
        }

        if kind.starts_with("preproc_")
            && let Some(macro_block) = MacroShaker::parse_directive(block_text, self.blocks.len())
        {
            let mut refs = BlockRefs::default();
            for name in macro_block.refs {
                refs.value_refs.push(ValueRef {
                    target: ScopedRef::unqualified(name),
                    arity: None,
                });
            }
            let block_kind = if macro_block.is_undef {
                BlockKind::MacroUndef {
                    name: macro_block.name.clone(),
                }
            } else {
                BlockKind::MacroDef {
                    name: macro_block.name.clone(),
                }
            };
            let defined = if macro_block.is_undef {
                Vec::new()
            } else {
                vec![macro_block.name]
            };
            self.blocks.push(CodeBlock {
                source_file: ctx.full_path.to_path_buf(),
                is_entry: ctx.is_entry,
                is_root: macro_block.always_keep,
                namespaces: ctx.current_ns.clone(),
                inline_mask: ctx.inline_mask.clone(),
                defined_symbols: defined,
                is_type: false,
                arity: None,
                owner_type: None,
                base_types: Vec::new(),
                kind: block_kind,
                refs,
                members: Vec::new(),
                block_start,
                raw_text: block_text.to_string(),
            });
            return Ok(());
        }

        let block_kind = BundleUtilities::classify_block(child, ctx.source);
        let members = BundleUtilities::extract_members(child, ctx.source);
        let mut refs = if !members.is_empty() {
            BundleUtilities::class_header(child, ctx.source)
        } else {
            match &block_kind {
                BlockKind::Operator { sig_refs, .. } => (**sig_refs).clone(),
                _ => ScopeWalker::collect_body(child, ctx.source),
            }
        };

        if kind.starts_with("preproc_") {
            for cond_ident in BundleUtilities::cond_refs(child, ctx.source) {
                refs.value_refs.push(ValueRef {
                    target: ScopedRef::unqualified(cond_ident),
                    arity: None,
                });
            }
        }

        let defined = BundleUtilities::declared_symbols(child, ctx.source);
        let is_type = BundleUtilities::is_typename(child);
        let arity = BundleUtilities::extract_arity(child, ctx.source);
        let owner_type = BundleUtilities::extract_owner(child, ctx.source);
        let base_types = BundleUtilities::extract_bases(child, ctx.source);
        let macro_root = ctx.is_entry && Self::is_macronode(child) && self.uses_macro(block_text);
        let is_root = ctx.is_entry && (BundleUtilities::is_root(child, ctx.source) || macro_root);

        self.blocks.push(CodeBlock {
            source_file: ctx.full_path.to_path_buf(),
            is_entry: ctx.is_entry,
            is_root,
            namespaces: ctx.current_ns.clone(),
            inline_mask: ctx.inline_mask.clone(),
            defined_symbols: defined,
            is_type,
            arity,
            owner_type,
            base_types,
            kind: block_kind,
            refs,
            members,
            block_start,
            raw_text: block_text.to_string(),
        });
        Ok(())
    }

    /// checks whether an entry AST node can represent a standalone macro invocation.
    fn is_macronode(node: Node) -> bool {
        matches!(
            node.kind(),
            "expression_statement"
                | "declaration"
                | "ERROR"
                | "type_definition"
                | "labeled_statement"
        ) || node.has_error()
    }

    /// returns whether `block_text` references any collected header `#define` macro name.
    fn uses_macro(&self, block_text: &str) -> bool {
        let mut idents = HashSet::new();
        BundleUtilities::extract_idents(block_text, &mut idents);
        self.blocks.iter().any(|block| {
            if block.is_entry {
                return false;
            }
            match &block.kind {
                BlockKind::MacroDef { name } => idents.contains(name),
                _ => false,
            }
        })
    }

    /// extracts the directive keyword from a trimmed preprocessor line when present.
    fn directive_word(trimmed: &str) -> Option<&str> {
        let rest = trimmed.strip_prefix('#')?.trim_start_matches([' ', '\t']);
        let len = rest
            .find(|character: char| !LexUtil::is_ident(character))
            .unwrap_or(rest.len());
        if len == 0 { None } else { Some(&rest[..len]) }
    }

    /// collects local dependencies and returns the remaining entry source lines
    /// with dependency markers removed.
    fn parse_includes(
        &mut self,
        entry_clean: &str,
        entry_path: &Path,
        resolver: &Resolver,
        parser: &mut Parser,
    ) -> Result<Vec<String>> {
        let mut main_lines = Vec::new();
        let mut cond_depth = 0usize;
        for line in entry_clean.lines() {
            let trimmed = line.trim();
            if let Some(keyword) = Self::directive_word(trimmed) {
                if matches!(keyword, "if" | "ifdef" | "ifndef") {
                    cond_depth += 1;
                } else if keyword == "endif" {
                    cond_depth = cond_depth.saturating_sub(1);
                }
            }

            if let Some(include) = parse_include(trimmed) {
                if let Some(resolved) = resolver.resolve(&include, entry_path) {
                    self.collect_header(&resolved, resolver, parser)?;
                } else {
                    let formatted =
                        BundleUtilities::format_include(&include.path, include.is_quote);
                    self.system_includes.push(IncludeEntry {
                        header: formatted,
                        source_file: entry_path.to_path_buf(),
                        conditional: cond_depth > 0,
                    });
                }
            } else if !trimmed.starts_with("#pragma once") {
                main_lines.push(line.to_string());
            }
        }

        Ok(main_lines)
    }

    /// runs fixed-point macro shaking over collected header (and entry when shaken) macros.
    fn shake_macros(&self, seeds: &HashSet<String>) -> HashSet<usize> {
        Self::shake_macros_for(&self.blocks, seeds, self.options.keep_entry)
    }

    /// runs fixed-point macro shaking over `blocks` given `seeds` and `keep_entry`.
    pub(crate) fn shake_macros_for(
        blocks: &[CodeBlock],
        seeds: &HashSet<String>,
        keep_entry: bool,
    ) -> HashSet<usize> {
        let mut macro_blocks = Vec::new();
        for (index, block) in blocks.iter().enumerate() {
            if block.is_entry && keep_entry {
                continue;
            }
            match &block.kind {
                BlockKind::MacroDef { name } | BlockKind::MacroUndef { name } => {
                    let is_undef = matches!(block.kind, BlockKind::MacroUndef { .. });
                    let refs: HashSet<String> = block
                        .refs
                        .value_refs
                        .iter()
                        .map(|val_ref| val_ref.target.name.clone())
                        .collect();
                    macro_blocks.push(MacroBlock {
                        index,
                        name: name.clone(),
                        is_undef,
                        always_keep: block.is_root,
                        refs,
                    });
                }
                _ => {}
            }
        }
        MacroShaker::shake(&macro_blocks, seeds)
    }

    /// extracts C++ identifier tokens from `text` into `refs`.
    pub(crate) fn extract_idents(text: &str, refs: &mut HashSet<String>) {
        BundleUtilities::extract_idents(text, refs);
    }

    /// extracts blocks, system includes, and exact source buffers matching Clang's view.
    pub(crate) fn extract_unit(
        entry: &Path,
        resolver: &Resolver,
        options: ShakeOptions,
    ) -> Result<ExtractedUnit> {
        let mut shaker = Self::with_options(options);
        let mut parser = Parser::new();
        let lang_err = "Failed to load tree-sitter C++ grammar";
        parser
            .set_language(&tree_sitter_cpp::LANGUAGE.into())
            .context(lang_err)?;

        let entry_path = entry.canonicalize().unwrap_or_else(|_| entry.to_path_buf());
        let read_err = || format!("Failed to read entry file: {}", entry_path.display());
        let raw_bytes = fs::read(&entry_path).with_context(read_err)?;
        let entry_bytes = if options.strip_local {
            let raw_text = String::from_utf8_lossy(&raw_bytes);
            let stripped = LocalStripper::strip_local(&raw_text).into_bytes();
            if stripped != raw_bytes {
                shaker.any_stripped = true;
            }
            stripped
        } else {
            raw_bytes
        };

        shaker
            .file_buffers
            .insert(entry_path.clone(), entry_bytes.clone());

        let entry_clean = strip_comments(&String::from_utf8_lossy(&entry_bytes));
        let body_lines = shaker.parse_includes(&entry_clean, &entry_path, resolver, &mut parser)?;
        let entry_body = body_lines.join("\n");

        let parse_err = "Failed to parse main entry file";
        let main_tree = parser.parse(&entry_bytes, None).context(parse_err)?;
        let mut ctx = ExtractCtx {
            source: &entry_bytes,
            resolver,
            full_path: &entry_path,
            parser: &mut parser,
            current_ns: Vec::new(),
            inline_mask: Vec::new(),
            is_entry: true,
        };
        shaker.extract_blocks(main_tree.root_node(), &mut ctx)?;

        for block in &mut shaker.blocks {
            if block.is_entry && matches!(block.kind, BlockKind::Directive) {
                let kept_lines: Vec<&str> = block
                    .raw_text
                    .lines()
                    .filter(|line| parse_include(line).is_none())
                    .collect();
                block.raw_text = kept_lines.join("\n");
            }
        }

        let local_files = shaker.file_buffers.keys().cloned().collect();
        Ok(ExtractedUnit {
            blocks: shaker.blocks,
            system_includes: shaker.system_includes,
            entry_path,
            entry_body,
            file_buffers: shaker.file_buffers,
            any_stripped: shaker.any_stripped,
            local_files,
        })
    }
}

impl BundleStrategy for TreeSitterShaker {
    /// parses entry and its transitive local headers, shakes unreachable declarations, and
    /// returns the single-file C++ bundle.
    fn bundle(&mut self, entry: &Path, resolver: &Resolver) -> Result<String> {
        self.visited_files.clear();
        self.system_includes.clear();
        self.blocks.clear();
        self.file_buffers.clear();
        self.any_stripped = false;

        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_cpp::LANGUAGE.into())
            .context("Failed to load tree-sitter C++ grammar")?;
        let entry_path = entry.canonicalize().unwrap_or_else(|_| entry.to_path_buf());
        let raw_bytes = fs::read(&entry_path)?;
        let entry_bytes = if self.options.strip_local {
            let raw_text = String::from_utf8_lossy(&raw_bytes);
            LocalStripper::strip_local(&raw_text).into_bytes()
        } else {
            raw_bytes
        };

        let entry_clean = strip_comments(&String::from_utf8_lossy(&entry_bytes));
        let body_lines = self.parse_includes(&entry_clean, &entry_path, resolver, &mut parser)?;
        let body_text = body_lines.join("\n");

        let main_tree = parser
            .parse(body_text.as_bytes(), None)
            .context("Failed to parse main entry file")?;
        let mut ctx = ExtractCtx {
            source: body_text.as_bytes(),
            resolver,
            full_path: &entry_path,
            parser: &mut parser,
            current_ns: Vec::new(),
            inline_mask: Vec::new(),
            is_entry: true,
        };
        self.extract_blocks(main_tree.root_node(), &mut ctx)?;

        let entry_text = if self.options.keep_entry {
            Some(body_text.as_str())
        } else {
            None
        };
        let resolved = SemanticResolver::resolve(&self.blocks, self.options, entry_text);
        let mut macro_seeds = resolved.macro_seeds.clone();
        if self.options.keep_entry {
            BundleUtilities::extract_idents(&body_text, &mut macro_seeds);
        }

        let kept_macros = self.shake_macros(&macro_seeds);

        let output = SourceSlicer::assemble(AssemblyInput {
            blocks: &self.blocks,
            resolved: &resolved,
            kept_macros: &kept_macros,
            sys_includes: &self.system_includes,
            entry_path: &entry_path,
            entry_text,
            keep_methods: self.options.keep_methods,
            dedup_includes: self.options.dedup_includes,
            banner: "Tree-Sitter AST Shaker",
        });
        Ok(output)
    }
}

/// private helpers for syntax-tree and symbol inspection.
struct BundleUtilities;

#[cfg(test)]
/// unit tests for tree-based bundling and symbol retention.
mod tests {

    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// creates a unique temporary directory for header bundling tests.
    fn temp_workspace(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("{prefix}_{}_{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// verifies transitive dependencies and live operator overloads are retained while unused
    /// operators and unreachable declarations are removed across nested guarded headers.
    #[test]
    fn bundle_reachability() {
        let dir = temp_workspace("argo_ts_test");

        let inner_h = dir.join("inner.hpp");

        let lib_h = dir.join("lib.hpp");

        let main_cpp = dir.join("main.cpp");
        fs::write(
            &inner_h,
            concat!(
                "#ifndef INNER_HPP\n",
                "#define INNER_HPP\n",
                "int used_helper(int x) { return x + 1; }\n",
                "int unused_helper(int x) { return x - 1; }\n",
                "#endif\n",
            ),
        )
        .unwrap();
        fs::write(
            &lib_h,
            concat!(
                "#ifndef LIB_HPP\n",
                "#define LIB_HPP\n",
                "#include <iostream>\n",
                "#include \"inner.hpp\"\n",
                "struct Point { int x; int y; };\n",
                "Point operator+(const Point& a, const Point& b) { return {a.x + b.x, a.y + b.y}; }\n",
                "std::ostream& operator<<(std::ostream& os, const Point& p) { return os << used_helper(p.x); }\n",
                "struct DeadType { int z; };\n",
                "DeadType operator+(const DeadType& a, const DeadType& b) { return {a.z + b.z}; }\n",
                "int dead_fn() { return 99; }\n",
                "#endif\n",
            ),
        )
        .unwrap();
        fs::write(
            &main_cpp,
            concat!(
                "#include \"lib.hpp\"\n",
                "int main() { Point p{1, 2}; std::cout << p; }\n",
            ),
        )
        .unwrap();

        let resolver = Resolver::new(vec![dir.clone()]);

        let mut shaker = TreeSitterShaker::new();

        let bundled = shaker.bundle(&main_cpp, &resolver).unwrap();
        assert!(bundled.contains("#include <iostream>"));
        assert!(bundled.contains("struct Point"));
        assert!(!bundled.contains("operator+("));
        assert!(bundled.contains("operator<<("));
        assert!(bundled.contains("used_helper"));
        assert!(!bundled.contains("unused_helper"));
        assert!(
            !bundled.contains("DeadType"),
            "DeadType should have been shaken out; bundled:\n{bundled}"
        );
        assert!(!bundled.contains("dead_fn"));
        assert!(!bundled.contains("LIB_HPP"));
        assert!(!bundled.contains("INNER_HPP"));

        let _ = fs::remove_dir_all(&dir);
    }

    /// verifies conditional headers remain intact and qualified operators are identified.
    #[test]
    fn conditional_operator() {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_cpp::LANGUAGE.into())
            .unwrap();
        let source = concat!(
            "#ifndef FLAG\n",
            "#define FLAG 1\n",
            "int x = 1;\n",
            "#else\n",
            "int x = 2;\n",
            "#endif\n",
            "bool Point::operator==(const Point& other) const { return true; }\n",
        );

        let tree = parser.parse(source.as_bytes(), None).unwrap();

        let root = tree.root_node();

        let mut cursor = root.walk();

        let children: Vec<_> = root.named_children(&mut cursor).collect();
        assert_eq!(children.len(), 2);
        assert!(BundleUtilities::include_guard(children[0], source.as_bytes()).is_none());
        assert!(BundleUtilities::has_operator(children[1]));
        assert_eq!(
            BundleUtilities::declared_symbols(children[1], source.as_bytes()),
            vec!["operator==".to_string()]
        );
    }
}
