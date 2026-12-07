use super::super::*;
use super::BundleStrategy;
use crate::bundler::comment::strip_comments;
use crate::bundler::lexer::LexUtil;
use crate::bundler::resolver::{Resolver, parse_include};
use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use tree_sitter::{Node, Parser};

/// Top-level declaration or preprocessor directive extracted from an included header.
#[derive(Debug, Clone)]
struct CodeBlock {
    /// Source slice of the declaration or directive including any trailing semicolon.
    raw_text: String,
    /// Symbols defined by this block that can satisfy dependencies of other blocks.
    defined_symbols: Vec<String>,
    /// Symbols referenced inside this block's signature, initializer, or body.
    referenced_symbols: HashSet<String>,
    /// Whether this block must be retained unconditionally (e.g. non-guard preprocessor lines or
    /// `using` declarations).
    always_keep: bool,
    /// Whether this block is a `#define` macro definition.
    is_macro: bool,
    /// Whether this block defines an overloaded C++ `operator`.
    is_operator: bool,
    /// Enclosing namespace stack at the point where this block was declared.
    namespaces: Vec<String>,
}

/// Bundles C++ translation units using Tree-sitter AST parsing and reachability-based
/// dead-code elimination across included library headers.
pub struct TreeSitterShaker {
    /// Canonical paths of headers already parsed so diamond includes are processed once.
    visited_files: HashSet<PathBuf>,
    /// Unresolved system or external `#include` targets hoisted to the bundle header.
    system_includes: HashSet<String>,
    /// Ordered top-level blocks collected from all resolved local headers.
    library_blocks: Vec<CodeBlock>,
}

impl Default for TreeSitterShaker {
    fn default() -> Self {
        Self::new()
    }
}

impl TreeSitterShaker {
    /// Creates an empty [`TreeSitterShaker`] instance.
    pub fn new() -> Self {
        Self {
            visited_files: HashSet::new(),
            system_includes: HashSet::new(),
            library_blocks: Vec::new(),
        }
    }

    /// Parses `file` with Tree-sitter and extracts its top-level blocks and transitive includes.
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

        let source = match fs::read(&full_path) {
            Ok(bytes) => bytes,
            Err(err) => {
                let read_err = || format!("Failed to read header: {}", full_path.display());
                return Err(err).with_context(read_err);
            }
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

    /// Walks the named children of `node` and extracts declarations, namespaces, and includes.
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

    /// Processes a single named non-comment AST child, descending into namespaces and
    /// `#ifndef`/`#define` include guards or recording a [`CodeBlock`].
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
                self.system_includes.insert(formatted);
            }
            return Ok(());
        }

        let macro_def = kind == "preproc_def" || kind == "preproc_function_def";
        let always_keep = kind.starts_with("preproc_") || kind == "using_declaration";
        let is_operator = BundleUtilities::has_operator(child);

        let defined = BundleUtilities::declared_symbols(child, source);
        let referenced = BundleUtilities::referenced_symbols(child, source);

        self.library_blocks.push(CodeBlock {
            raw_text: block_text.to_string(),
            defined_symbols: defined,
            referenced_symbols: referenced,
            always_keep,
            is_macro: macro_def,
            is_operator,
            namespaces: current_ns.clone(),
        });

        Ok(())
    }

    /// Scans the entry translation unit for `#include` directives and returns the remaining body
    /// lines with local includes and `#pragma once` removed.
    fn parse_includes(
        &mut self,
        entry_clean: &str,
        entry_path: &Path,
        resolver: &Resolver,
        parser: &mut Parser,
    ) -> Result<Vec<String>> {
        let mut main_lines = Vec::new();

        for line in entry_clean.lines() {
            let trimmed = line.trim();
            if let Some(include) = parse_include(trimmed) {
                if let Some(resolved) = resolver.resolve(&include, entry_path) {
                    self.collect_header(&resolved, resolver, parser)?;
                } else {
                    let formatted =
                        BundleUtilities::format_include(&include.path, include.is_quote);
                    self.system_includes.insert(formatted);
                }
            } else if !trimmed.starts_with("#pragma once") {
                main_lines.push(line.to_string());
            }
        }

        Ok(main_lines)
    }

    /// Collects the initial seed set of symbols referenced by the entry file and non-macro
    /// unconditionally retained header blocks.
    fn find_alive(&self, entry_bytes: &[u8], parser: &mut Parser) -> Result<HashSet<String>> {
        let main_tree = parser
            .parse(entry_bytes, None)
            .context("Failed to parse main entry file")?;
        let mut alive = BundleUtilities::referenced_symbols(main_tree.root_node(), entry_bytes);
        for block in &self.library_blocks {
            if block.always_keep && !block.is_macro {
                for reference in &block.referenced_symbols {
                    alive.insert(reference.clone());
                }
            }
        }
        Ok(alive)
    }

    /// Performs BFS reachability using a pre-indexed `symbol_map` and a fixed-point pass for
    /// `operator` overloads referencing retained library-defined types, returning
    /// `(alive_symbols, kept_operator_indices)`.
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

    /// Reassembles hoisted system headers, retained library blocks grouped by namespace, and the
    /// entry translation unit body.
    fn reassemble(
        &self,
        main_lines: &[String],
        alive: &HashSet<String>,
        kept_ops: &HashSet<usize>,
    ) -> String {
        let mut output = String::new();
        output
            .push_str("// ====================================================================\n");
        output.push_str("// Bundled by Argonaut (Tree-Sitter AST Shaker)\n");
        output.push_str(
            "// ====================================================================\n\n",
        );

        let mut sorted: Vec<_> = self.system_includes.iter().cloned().collect();
        sorted.sort();
        for symbol in sorted {
            output.push_str(&format!("#include {}\n", symbol));
        }
        output.push('\n');

        let mut current_ns: Vec<String> = Vec::new();

        for (idx, block) in self.library_blocks.iter().enumerate() {
            let is_alive = block.always_keep
                || kept_ops.contains(&idx)
                || block
                    .defined_symbols
                    .iter()
                    .any(|symbol| alive.contains(symbol));

            if is_alive && !block.raw_text.is_empty() {
                let target_ns = &block.namespaces;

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

                output.push_str(&block.raw_text);
                output.push_str("\n\n");
            }
        }

        while current_ns.pop().is_some() {
            output.push_str("}\n");
        }

        output.push_str(&main_lines.join("\n"));
        output.replace("\n\n\n\n", "\n\n").replace("\n\n\n", "\n\n")
    }
}

impl BundleStrategy for TreeSitterShaker {
    /// Parses `entry` and its transitive local headers, shakes unreachable declarations, and
    /// returns the single-file C++ bundle.
    fn bundle(&mut self, entry: &Path, resolver: &Resolver) -> Result<String> {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_cpp::LANGUAGE.into())
            .context("Failed to load tree-sitter C++ grammar")?;

        let entry_bytes = fs::read(entry)?;
        let entry_clean = strip_comments(&String::from_utf8_lossy(&entry_bytes));

        let body_lines = self.parse_includes(&entry_clean, entry, resolver, &mut parser)?;
        let alive_symbols = self.find_alive(&entry_bytes, &mut parser)?;
        let (alive_symbols, kept_operators) = self.tree_shake(alive_symbols);
        let output = self.reassemble(&body_lines, &alive_symbols, &kept_operators);
        Ok(output)
    }
}

/// AST inspection helpers for [`TreeSitterShaker`].
struct BundleUtilities;

impl BundleUtilities {
    /// Formats an unresolved include target back into `"..."` or `<...>` syntax.
    fn format_include(path: &str, is_quote: bool) -> String {
        if is_quote {
            format!("\"{path}\"")
        } else {
            format!("<{path}>")
        }
    }

    /// Detects whether `node` is a `#ifndef GUARD ... #define GUARD ... #endif` include guard
    /// without an `#else`/`#elif` branch, returning the matching `preproc_def` node to skip.
    fn include_guard<'a>(node: Node<'a>, source: &[u8]) -> Option<Node<'a>> {
        if node.kind() != "preproc_ifdef" {
            return None;
        }
        let directive = node.child(0)?;
        if directive.kind() != "#ifndef" {
            return None;
        }
        if node.child_by_field_name("alternative").is_some() {
            return None;
        }

        let name_node = node.child_by_field_name("name")?;
        let guard_name = name_node.utf8_text(source).ok()?;

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if !child.is_named() || child.kind() == "comment" || child.id() == name_node.id() {
                continue;
            }
            if child.kind() != "preproc_def" {
                return None;
            }
            let def_name = child.child_by_field_name("name")?;
            if def_name.utf8_text(source).ok() == Some(guard_name) {
                return Some(child);
            }
            return None;
        }

        None
    }

    /// Returns `true` when `node` declares or defines an `operator_name` overload.
    fn has_operator(node: Node) -> bool {
        match node.kind() {
            "operator_name" => true,
            "template_declaration" => {
                let mut cursor = node.walk();
                node.children(&mut cursor)
                    .filter(|child| {
                        child.kind() != "template_parameter_list" && child.kind() != "template"
                    })
                    .any(Self::has_operator)
            }
            "function_definition" | "declaration" => {
                let mut cursor = node.walk();
                node.children_by_field_name("declarator", &mut cursor)
                    .any(Self::has_operator)
            }
            "init_declarator"
            | "function_declarator"
            | "pointer_declarator"
            | "array_declarator" => node
                .child_by_field_name("declarator")
                .is_some_and(Self::has_operator),
            "reference_declarator" | "parenthesized_declarator" => {
                let mut cursor = node.walk();
                node.named_children(&mut cursor).any(Self::has_operator)
            }
            "qualified_identifier" | "template_function" | "template_method" => node
                .child_by_field_name("name")
                .is_some_and(Self::has_operator),
            _ => false,
        }
    }

    /// Extracts all symbol names declared or defined by `node`.
    fn declared_symbols(node: Node, source: &[u8]) -> Vec<String> {
        let mut symbols = Vec::new();
        let field_text = |node: Node, field: &str, source: &[u8]| {
            let field_node = node.child_by_field_name(field)?;
            let text = field_node.utf8_text(source).ok()?;
            Some(text.to_owned())
        };
        match node.kind() {
            "preproc_def" | "preproc_function_def" => {
                if let Some(symbol) = field_text(node, "name", source) {
                    symbols.push(symbol);
                }
            }
            "operator_name" => {
                if let Ok(text) = node.utf8_text(source) {
                    symbols.push(text.to_owned());
                }
            }
            "template_declaration" => {
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    if child.kind() != "template_parameter_list" && child.kind() != "template" {
                        symbols.extend(Self::declared_symbols(child, source));
                    }
                }
            }
            "namespace_definition" => {
                if let Some(body) = node.child_by_field_name("body") {
                    let mut cursor = body.walk();
                    for child in body.children(&mut cursor) {
                        symbols.extend(Self::declared_symbols(child, source));
                    }
                }
            }
            "class_specifier" | "struct_specifier" | "enum_specifier" | "union_specifier"
            | "alias_declaration" => {
                if let Some(symbol) = field_text(node, "name", source) {
                    symbols.push(symbol);
                }
            }
            "function_definition" | "declaration" | "type_definition" => {
                if let Some(type_node) = node.child_by_field_name("type") {
                    symbols.extend(Self::declared_symbols(type_node, source));
                }
                let mut cursor = node.walk();
                for child in node.children_by_field_name("declarator", &mut cursor) {
                    if let Some(identifier) = Self::extract_core(child, source) {
                        symbols.push(identifier);
                    }
                }
            }
            _ => {}
        }
        symbols
    }

    /// Recursively unwraps C++ declarators and qualified names to extract the core symbol name.
    fn extract_core(node: Node, source: &[u8]) -> Option<String> {
        match node.kind() {
            "identifier" | "type_identifier" | "field_identifier" | "destructor_name"
            | "operator_name" => node.utf8_text(source).ok().map(|text| text.to_string()),
            "qualified_identifier" | "template_function" | "template_method" => node
                .child_by_field_name("name")
                .and_then(|name| Self::extract_core(name, source)),
            "init_declarator"
            | "function_declarator"
            | "pointer_declarator"
            | "array_declarator" => node
                .child_by_field_name("declarator")
                .and_then(|declarator| Self::extract_core(declarator, source)),
            "reference_declarator" | "parenthesized_declarator" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if let Some(name) = Self::extract_core(child, source) {
                        return Some(name);
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// Collects all identifier, type, namespace, operator, and macro-argument references under
    /// `node`.
    fn referenced_symbols(node: Node, source: &[u8]) -> HashSet<String> {
        let mut refs = HashSet::new();
        let mut stack = vec![node];

        while let Some(current) = stack.pop() {
            if current.kind() == "comment" {
                continue;
            }

            if current.kind() == "preproc_arg" {
                if let Ok(text) = current.utf8_text(source) {
                    Self::extract_idents(text, &mut refs);
                }
                continue;
            }

            if current.kind() == "operator_name" {
                if let (false, Ok(text)) = (Self::declared_op(current), current.utf8_text(source)) {
                    refs.insert(text.to_string());
                }
                continue;
            }

            if current.child_count() == 0 {
                let is_ident = matches!(
                    current.kind(),
                    "identifier" | "type_identifier" | "field_identifier" | "namespace_identifier"
                );
                if let (true, Ok(text)) = (is_ident, current.utf8_text(source)) {
                    refs.insert(text.to_string());
                }
            } else {
                let mut cursor = current.walk();
                for child in current.children(&mut cursor) {
                    stack.push(child);
                }
            }
        }
        refs
    }

    /// Returns `true` when an `operator_name` node sits in a declaration's declarator chain
    /// rather than an explicit call or expression reference.
    fn declared_op(node: Node) -> bool {
        let mut child = node;
        while let Some(parent) = child.parent() {
            match parent.kind() {
                "function_definition" | "declaration" => {
                    return parent
                        .child_by_field_name("declarator")
                        .is_some_and(|decl| decl.id() == child.id())
                        || {
                            let mut cursor = parent.walk();
                            parent
                                .children_by_field_name("declarator", &mut cursor)
                                .any(|decl| decl.id() == child.id())
                        };
                }
                "function_declarator"
                | "pointer_declarator"
                | "array_declarator"
                | "init_declarator" => {
                    if parent
                        .child_by_field_name("declarator")
                        .is_none_or(|decl| decl.id() != child.id())
                    {
                        return false;
                    }
                }
                "qualified_identifier" | "template_function" | "template_method" => {
                    if parent
                        .child_by_field_name("name")
                        .is_none_or(|name| name.id() != child.id())
                    {
                        return false;
                    }
                }
                "reference_declarator" | "parenthesized_declarator" => {}
                _ => return false,
            }
            child = parent;
        }
        false
    }

    /// Scans raw preprocessor text `text` for identifier words and inserts them into `refs`.
    fn extract_idents(text: &str, refs: &mut HashSet<String>) {
        let mut current_word = String::new();
        for ch in text.chars() {
            if LexUtil::is_ident(ch) {
                current_word.push(ch);
            } else if !current_word.is_empty() {
                Self::push_ident(&current_word, refs);
                current_word.clear();
            }
        }

        if !current_word.is_empty() {
            Self::push_ident(&current_word, refs);
        }
    }

    /// Inserts `word` into `refs` when it begins with an alphabetic character or underscore.
    fn push_ident(word: &str, refs: &mut HashSet<String>) {
        match word.chars().next() {
            Some(first) if first.is_alphabetic() || first == UNDERSCORE => {
                refs.insert(word.to_string());
            }
            _ => {}
        }
    }
}

#[cfg(test)]
/// Unit tests for [`TreeSitterShaker`] and [`BundleUtilities`].
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// Creates a unique temporary directory for header bundling tests.
    fn temp_workspace(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("{prefix}_{}_{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Verifies dead-code elimination, transitive retention, operator overloads, and include
    /// guard recursion in [`TreeSitterShaker`].
    #[test]
    fn tree_sitter_shakes_unused_code_keeps_operators_and_recurses_include_guards() {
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

    /// Verifies `#ifndef` with `#else` is not unpacked as an include guard, and qualified
    /// operators like `Point::operator==` are extracted properly.
    #[test]
    fn tree_sitter_preserves_conditional_ifndef_and_extracts_qualified_operator() {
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
