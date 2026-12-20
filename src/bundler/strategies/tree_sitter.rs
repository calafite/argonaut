// author: Walter Linhares
// created: 2026-06-23
// modified: 2026-12-20

use super::super::*;
use super::BundleStrategy;
use crate::bundler::comment::strip_comments;
use crate::bundler::hygiene::BundleHygiene;
use crate::bundler::includes::{IncludeEntry, IncludePruner};
use crate::bundler::lexer::LexUtil;
use crate::bundler::local_strip::LocalStripper;
use crate::bundler::macros::{MacroBlock, MacroShaker};
use crate::bundler::options::ShakeOptions;
use crate::bundler::resolver::{Resolver, parse_include};
use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use tree_sitter::{Node, Parser};

mod ast;

/// top-level declaration or preprocessor directive extracted from an included header.
#[derive(Debug, Clone)]
struct CodeBlock {
    /// source slice of the declaration or directive including any trailing semicolon.
    raw_text: String,

    /// symbols defined by this block that can satisfy dependencies of other blocks.
    defined_symbols: Vec<String>,

    /// symbols referenced inside this block's signature, initializer, or body.
    referenced_symbols: HashSet<String>,

    /// whether this block must be retained unconditionally (e.g. non-guard preprocessor lines or
    /// using declarations).
    always_keep: bool,

    /// whether this block defines or undefines a macro.
    is_macro: bool,

    /// whether this block is an `#undef` directive.
    is_undef: bool,

    /// macro identifier name when `is_macro` is true.
    macro_name: Option<String>,

    /// whether this block defines an overloaded C++ operator.
    is_operator: bool,

    /// enclosing namespace stack at the point where this block was declared.
    namespaces: Vec<String>,

    /// canonical path of the header file containing this block.
    source_file: PathBuf,
}

/// bundles C++ translation units using Tree-sitter AST parsing and reachability-based
/// dead-code elimination across included library headers.
pub struct TreeSitterShaker {
    /// canonical paths of headers already parsed so diamond includes are processed once.
    visited_files: HashSet<PathBuf>,

    /// unresolved system targets collected alongside provenance and conditional context.
    system_includes: Vec<IncludeEntry>,

    /// ordered top-level blocks collected from all resolved local headers.
    library_blocks: Vec<CodeBlock>,

    /// dead-code elimination scope flags controlling local stripping and deduplication.
    options: ShakeOptions,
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
            library_blocks: Vec::new(),
            options,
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
            LocalStripper::strip_local(&raw_text).into_bytes()
        } else {
            raw_bytes
        };

        let tree = parser
            .parse(&source, None)
            .context("Tree sitter failed to build syntax tree")?;
        let mut current_ns = Vec::new();
        self.extract_blocks(
            tree.root_node(),
            &source,
            resolver,
            &full_path,
            parser,
            &mut current_ns,
        )?;
        Ok(())
    }

    /// walks the named children of node and extracts declarations, namespaces, and includes.
    fn extract_blocks<'a>(
        &mut self,
        node: Node<'a>,
        source: &[u8],
        resolver: &Resolver,
        full_path: &Path,
        parser: &mut Parser,
        current_ns: &mut Vec<String>,
    ) -> Result<()> {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if !child.is_named() || child.kind() == "comment" {
                continue;
            }
            self.extract_child(child, source, resolver, full_path, parser, current_ns)?;
        }

        Ok(())
    }

    /// processes a single named non-comment AST child, descending into namespaces and
    /// include guards or records a code block.
    fn extract_child<'a>(
        &mut self,
        child: Node<'a>,
        source: &[u8],
        resolver: &Resolver,
        full_path: &Path,
        parser: &mut Parser,
        current_ns: &mut Vec<String>,
    ) -> Result<()> {
        let kind = child.kind();
        if kind == "namespace_definition" {
            let name = match child.child_by_field_name("name") {
                Some(name_node) => name_node.utf8_text(source).unwrap_or_default().to_string(),
                None => String::new(),
            };
            if let Some(body) = child.child_by_field_name("body") {
                current_ns.push(name);
                self.extract_blocks(body, source, resolver, full_path, parser, current_ns)?;
                current_ns.pop();
            }

            return Ok(());
        }

        let guard_def = if kind == "preproc_ifdef" {
            BundleUtilities::include_guard(child, source)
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
                self.extract_child(inner, source, resolver, full_path, parser, current_ns)?;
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

        let block_text = std::str::from_utf8(&source[child.start_byte()..end_byte])
            .unwrap_or_default()
            .trim();
        if block_text.starts_with("#pragma once") {
            return Ok(());
        }

        if let Some(include) = parse_include(block_text) {
            if let Some(resolved) = resolver.resolve(&include, full_path) {
                self.collect_header(&resolved, resolver, parser)?;
            } else {
                let formatted = BundleUtilities::format_include(&include.path, include.is_quote);
                self.system_includes.push(IncludeEntry {
                    header: formatted,
                    source_file: full_path.to_path_buf(),
                    conditional: false,
                });
            }

            return Ok(());
        }

        let parsed_macro = if kind.starts_with("preproc_") {
            MacroShaker::parse_directive(block_text, self.library_blocks.len())
        } else {
            None
        };

        let is_operator = BundleUtilities::has_operator(child);
        let (is_macro, is_undef, macro_name, always_keep, defined, referenced) = match parsed_macro
        {
            Some(macro_block) => {
                let defined = if macro_block.is_undef {
                    Vec::new()
                } else {
                    vec![macro_block.name.clone()]
                };
                (
                    true,
                    macro_block.is_undef,
                    Some(macro_block.name),
                    macro_block.always_keep,
                    defined,
                    macro_block.refs,
                )
            }
            None => (
                false,
                false,
                None,
                kind.starts_with("preproc_") || kind == "using_declaration",
                BundleUtilities::declared_symbols(child, source),
                BundleUtilities::referenced_symbols(child, source),
            ),
        };

        self.library_blocks.push(CodeBlock {
            raw_text: block_text.to_string(),
            defined_symbols: defined,
            referenced_symbols: referenced,
            always_keep,
            is_macro,
            is_undef,
            macro_name,
            is_operator,
            namespaces: current_ns.clone(),
            source_file: full_path.to_path_buf(),
        });
        Ok(())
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

    /// collects the initial seed set of symbols referenced by the entry file and unconditionally
    /// retained header blocks.
    fn find_alive(&self, entry_refs: &HashSet<String>) -> HashSet<String> {
        let mut alive = entry_refs.clone();
        for block in &self.library_blocks {
            if block.always_keep {
                for reference in &block.referenced_symbols {
                    alive.insert(reference.clone());
                }
            }
        }

        alive
    }

    /// runs fixed-point macro shaking seeded by entry references and surviving non-macro blocks.
    fn shake_macros(
        &self,
        entry_refs: &HashSet<String>,
        alive: &HashSet<String>,
        kept_ops: &HashSet<usize>,
    ) -> HashSet<usize> {
        let mut seed_refs = entry_refs.clone();
        let mut macro_blocks = Vec::new();
        for (index, block) in self.library_blocks.iter().enumerate() {
            if block.is_macro {
                macro_blocks.push(MacroBlock {
                    index,
                    name: block.macro_name.clone().unwrap_or_default(),
                    is_undef: block.is_undef,
                    always_keep: block.always_keep,
                    refs: block.referenced_symbols.clone(),
                });
            } else {
                let is_kept = block.always_keep
                    || kept_ops.contains(&index)
                    || block
                        .defined_symbols
                        .iter()
                        .any(|symbol| alive.contains(symbol));
                if is_kept {
                    for reference in &block.referenced_symbols {
                        seed_refs.insert(reference.clone());
                    }
                }
            }
        }

        MacroShaker::shake(&macro_blocks, &seed_refs)
    }

    /// expands referenced symbols breadth-first until dependencies stop growing.
    /// also retains operators for live library types and returns reached names and operator indices.
    fn tree_shake(&self, mut alive: HashSet<String>) -> (HashSet<String>, HashSet<usize>) {
        let mut symbol_map: HashMap<String, Vec<usize>> = HashMap::new();
        for (idx, block) in self.library_blocks.iter().enumerate() {
            for symbol in &block.defined_symbols {
                symbol_map.entry(symbol.clone()).or_default().push(idx);
            }
        }

        let mut kept_ops = HashSet::new();

        let mut seen_blocks = vec![false; self.library_blocks.len()];

        let mut queue: VecDeque<String> = alive.iter().cloned().collect();
        loop {
            while let Some(symbol) = queue.pop_front() {
                if let Some(indices) = symbol_map.get(&symbol) {
                    for &idx in indices {
                        if seen_blocks[idx] {
                            continue;
                        }
                        seen_blocks[idx] = true;

                        let block = &self.library_blocks[idx];
                        for reference in &block.referenced_symbols {
                            if alive.insert(reference.clone()) {
                                queue.push_back(reference.clone());
                            }
                        }
                    }
                }
            }

            let mut added_op = false;
            for (idx, block) in self.library_blocks.iter().enumerate() {
                if !block.is_operator || kept_ops.contains(&idx) {
                    continue;
                }

                let defined_alive = block
                    .defined_symbols
                    .iter()
                    .any(|symbol| alive.contains(symbol));
                let refs_lib = block.referenced_symbols.iter().any(|reference| {
                    alive.contains(reference) && symbol_map.contains_key(reference)
                });
                if defined_alive || refs_lib {
                    kept_ops.insert(idx);
                    added_op = true;
                    for reference in &block.referenced_symbols {
                        if alive.insert(reference.clone()) {
                            queue.push_back(reference.clone());
                        }
                    }
                }
            }

            if !added_op {
                break;
            }
        }
        (alive, kept_ops)
    }

    /// reassembles hoisted system headers, retained library blocks grouped by namespace, and the
    /// entry translation unit body.
    fn reassemble(
        &self,
        main_lines: &[String],
        entry_path: &Path,
        alive: &HashSet<String>,
        kept_ops: &HashSet<usize>,
        kept_macros: &HashSet<usize>,
    ) -> String {
        let mut live_files = HashSet::new();
        live_files.insert(entry_path.to_path_buf());

        let mut kept_blocks = Vec::new();
        for (index, block) in self.library_blocks.iter().enumerate() {
            let is_alive = if block.is_macro {
                kept_macros.contains(&index)
            } else {
                block.always_keep
                    || kept_ops.contains(&index)
                    || block
                        .defined_symbols
                        .iter()
                        .any(|symbol| alive.contains(symbol))
            };
            if !is_alive {
                continue;
            }

            let clean_block = BundleHygiene::strip_block(&block.raw_text);
            let trimmed_block = clean_block.trim();
            if trimmed_block.is_empty() {
                continue;
            }

            live_files.insert(block.source_file.clone());
            kept_blocks.push((&block.namespaces, trimmed_block.to_string()));
        }

        let pruned_includes = IncludePruner::prune(
            &self.system_includes,
            &live_files,
            entry_path,
            self.options.dedup_includes,
        );

        let mut output = String::new();
        output
            .push_str("// ====================================================================\n");
        output.push_str("// Bundled by Argonaut (Tree-Sitter AST Shaker)\n");
        output.push_str(
            "// ====================================================================\n\n",
        );

        for header in pruned_includes {
            output.push_str(&format!("#include {}\n", header));
        }

        output.push('\n');

        let mut current_ns: Vec<String> = Vec::new();
        for (target_ns, block_text) in kept_blocks {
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

            for space in target_ns.iter().skip(common_len) {
                if space.is_empty() {
                    output.push_str("namespace {\n");
                } else {
                    output.push_str(&format!("namespace {} {{\n", space));
                }
                current_ns.push(space.clone());
            }

            output.push_str(&block_text);
            output.push_str("\n\n");
        }

        while current_ns.pop().is_some() {
            output.push_str("}\n");
        }

        let clean_entry = BundleHygiene::strip_block(&main_lines.join("\n"));
        output.push_str(&clean_entry);
        BundleHygiene::collapse_blanks(&output)
    }
}

impl BundleStrategy for TreeSitterShaker {
    /// parses entry and its transitive local headers, shakes unreachable declarations, and
    /// returns the single-file C++ bundle.
    fn bundle(&mut self, entry: &Path, resolver: &Resolver) -> Result<String> {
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

        let main_tree = parser
            .parse(&entry_bytes, None)
            .context("Failed to parse main entry file")?;
        let entry_refs = BundleUtilities::referenced_symbols(main_tree.root_node(), &entry_bytes);
        let initial_alive = self.find_alive(&entry_refs);

        let (alive_symbols, kept_operators) = self.tree_shake(initial_alive);
        let kept_macros = self.shake_macros(&entry_refs, &alive_symbols, &kept_operators);

        let output = self.reassemble(
            &body_lines,
            &entry_path,
            &alive_symbols,
            &kept_operators,
            &kept_macros,
        );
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

    /// verifies transitive dependencies and live operator overloads are retained while unreachable
    /// declarations are removed across nested guarded headers.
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
        assert!(bundled.contains("operator+("));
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
