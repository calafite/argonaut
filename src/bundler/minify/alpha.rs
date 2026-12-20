// author: Walter Linhares
// created: 2026-12-20
// modified: 2026-12-20

//! scope-safe Tree-sitter AST alpha-renaming for aggressive minification.

use super::dictionary::{CONSERVATIVE_RESERVED, PREPROC_PROTECTED};
use super::*;
use std::collections::{HashMap, HashSet};
use tree_sitter::{Node, Parser};

/// leading alphabetic characters permitted as the start of a renamed local identifier.
const ALPHA_LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";

/// alphanumeric base-62 characters permitted after the first character of a renamed identifier.
const ALPHA_BASE: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

/// single byte-range source replacement emitted during AST alpha-renaming.
#[derive(Debug, Clone)]
struct TextEdit {
    /// inclusive start byte offset in the original source text.
    start_byte: usize,

    /// exclusive end byte offset in the original source text.
    end_byte: usize,

    /// replacement identifier text.
    replacement: String,
}

/// preprocessor symbols collected across the translation unit before alpha-renaming.
#[derive(Debug, Default)]
struct DirectiveInfo {
    /// all identifiers appearing inside preprocessor directive lines.
    words: HashSet<String>,

    /// macro names whose replacement bodies contain `#` stringification or `##` pasting.
    unsafe_macros: HashSet<String>,
}

/// collects free and non-local identifiers inside a single function definition.
struct FreeCollector<'a> {
    /// UTF-8 bytes of the parsed source text.
    bytes: &'a [u8],

    /// lexical scope stack tracking declared local variables.
    frames: Vec<HashSet<String>>,

    /// identifiers referenced outside any local declaration scope.
    free_names: HashSet<String>,
}

impl<'a> FreeCollector<'a> {
    /// computes all free, type, field, and qualified identifiers inside `function_node`.
    fn collect(function_node: Node, bytes: &'a [u8]) -> HashSet<String> {
        let mut collector = Self {
            bytes,
            frames: Vec::new(),
            free_names: HashSet::new(),
        };
        collector.walk_function(function_node);
        collector.free_names
    }

    /// returns trimmed UTF-8 text for `node`.
    fn node_text(&self, node: Node) -> Option<&'a str> {
        node.utf8_text(self.bytes).ok().map(str::trim)
    }

    /// checks whether `name` is currently bound in an active scope frame.
    fn is_bound(&self, name: &str) -> bool {
        self.frames.iter().rev().any(|frame| frame.contains(name))
    }

    /// records `name` in the innermost active scope frame.
    fn bind_name(&mut self, name: String) {
        if let Some(frame) = self.frames.last_mut() {
            frame.insert(name);
        }
    }

    /// walks a `function_definition`, binding parameters before scanning its initializer list and body.
    fn walk_function(&mut self, node: Node) {
        self.frames.push(HashSet::new());
        if let Some(type_node) = node.child_by_field_name("type") {
            self.walk_type(type_node);
        }
        if let Some(declarator) = node.child_by_field_name("declarator") {
            self.walk_declarator(declarator);
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "field_initializer_list" => self.walk_initializers(child),
                "requires_clause" | "noexcept" | "compound_statement" | "try_statement" => {
                    self.walk_node(child);
                }
                _ => {}
            }
        }
        self.frames.pop();
    }

    /// walks a function declarator, registering parameter names and recording the function name as free.
    fn walk_declarator(&mut self, node: Node) {
        match node.kind() {
            "function_declarator" | "abstract_function_declarator" => {
                if let Some(inner) = node.child_by_field_name("declarator") {
                    self.walk_declarator(inner);
                }
                if let Some(parameters) = node.child_by_field_name("parameters") {
                    self.walk_parameters(parameters);
                }
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    match child.kind() {
                        "trailing_return_type" => self.walk_type(child),
                        "requires_clause" | "noexcept" => self.walk_node(child),
                        _ => {}
                    }
                }
            }
            "pointer_declarator" | "array_declarator" | "init_declarator" => {
                if let Some(inner) = node.child_by_field_name("declarator") {
                    self.walk_declarator(inner);
                }
            }
            "reference_declarator" | "parenthesized_declarator" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.walk_declarator(child);
                }
            }
            "operator_cast" => self.walk_type(node),
            "qualified_identifier" => self.walk_qualified(node),
            "template_function" | "template_method" => {
                if let Some(name) = node.child_by_field_name("name") {
                    self.collect_raw(name);
                }
                if let Some(arguments) = node.child_by_field_name("arguments") {
                    self.walk_arguments(arguments);
                }
            }
            _ => self.collect_raw(node),
        }
    }

    /// walks parameter declarations and binds each parameter name in the active scope frame.
    fn walk_parameters(&mut self, parameters: Node) {
        let mut cursor = parameters.walk();
        for child in parameters.named_children(&mut cursor) {
            if !matches!(
                child.kind(),
                "parameter_declaration"
                    | "optional_parameter_declaration"
                    | "variadic_parameter_declaration"
            ) {
                continue;
            }
            if let Some(type_node) = child.child_by_field_name("type") {
                self.walk_type(type_node);
            }
            if let Some(default_value) = child.child_by_field_name("default_value") {
                self.walk_node(default_value);
            }
            let declarator = match child.child_by_field_name("declarator") {
                Some(found) => found,
                None => continue,
            };
            let identifier = match AlphaRenamer::leaf_name(declarator) {
                Some(found) => found,
                None => continue,
            };
            if let Some(name) = self.node_text(identifier) {
                self.bind_name(name.to_string());
            }
        }
    }

    /// walks constructor member initializer lists, keeping initialized member identifiers free.
    fn walk_initializers(&mut self, node: Node) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if child.kind() == "field_initializer" {
                let mut inner = child.walk();
                for item in child.named_children(&mut inner) {
                    if item.kind() == "field_identifier" {
                        self.collect_raw(item);
                    } else {
                        self.walk_node(item);
                    }
                }
            } else {
                self.walk_node(child);
            }
        }
    }

    /// walks a statement or expression node in free-variable collection mode.
    fn walk_node(&mut self, node: Node) {
        match node.kind() {
            "comment" => {}
            "compound_statement" | "for_statement" | "if_statement" | "while_statement"
            | "switch_statement" | "do_statement" => {
                self.frames.push(HashSet::new());
                self.walk_children(node);
                self.frames.pop();
            }
            "for_range_loop" => {
                self.frames.push(HashSet::new());
                if let Some(init) = node.child_by_field_name("initializer") {
                    self.walk_node(init);
                }
                if let Some(type_node) = node.child_by_field_name("type") {
                    self.walk_type(type_node);
                }
                if let Some(right) = node.child_by_field_name("right") {
                    self.walk_node(right);
                }
                if let Some(declarator) = node.child_by_field_name("declarator") {
                    self.bind_variable(declarator);
                }
                if let Some(body) = node.child_by_field_name("body") {
                    self.walk_node(body);
                }
                self.frames.pop();
            }
            "catch_clause" => {
                self.frames.push(HashSet::new());
                if let Some(parameters) = node.child_by_field_name("parameters") {
                    self.walk_parameters(parameters);
                }
                if let Some(body) = node.child_by_field_name("body") {
                    self.walk_node(body);
                }
                self.frames.pop();
            }
            "lambda_expression" => self.walk_lambda(node),
            "declaration" => self.walk_declaration(node),
            "class_specifier" | "struct_specifier" | "union_specifier" | "enum_specifier"
            | "alias_declaration" | "type_definition" | "using_declaration" => {
                self.collect_raw(node);
            }
            "field_expression" => {
                if let Some(argument) = node.child_by_field_name("argument") {
                    self.walk_node(argument);
                }
                if let Some(field) = node.child_by_field_name("field") {
                    self.collect_raw(field);
                }
            }
            "initializer_pair" => {
                if let Some(designator) = node.child_by_field_name("designator") {
                    self.collect_raw(designator);
                }
                if let Some(value) = node.child_by_field_name("value") {
                    self.walk_node(value);
                }
            }
            "qualified_identifier" => self.walk_qualified(node),
            "template_function" | "template_method" | "template_type" => {
                if let Some(name) = node.child_by_field_name("name") {
                    self.collect_raw(name);
                }
                if let Some(arguments) = node.child_by_field_name("arguments") {
                    self.walk_arguments(arguments);
                }
            }
            "type_descriptor" => self.walk_type(node),
            "sizeof_expression" | "cast_expression" | "new_expression" => {
                if let Some(type_node) = node.child_by_field_name("type") {
                    self.walk_type(type_node);
                }
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if Some(child) != node.child_by_field_name("type") {
                        self.walk_node(child);
                    }
                }
            }
            "labeled_statement" => {
                if let Some(label) = node.child_by_field_name("label") {
                    self.collect_raw(label);
                }
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() != "statement_identifier" {
                        self.walk_node(child);
                    }
                }
            }
            "goto_statement" => self.collect_raw(node),
            "type_identifier" | "namespace_identifier" | "field_identifier" => {
                self.collect_raw(node);
            }
            "identifier" => match self.node_text(node) {
                Some(name) if !self.is_bound(name) => {
                    self.free_names.insert(name.to_string());
                }
                _ => {}
            },
            _ => self.walk_children(node),
        }
    }

    /// walks all named children of `node`.
    fn walk_children(&mut self, node: Node) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            self.walk_node(child);
        }
    }

    /// walks a `lambda_expression`, validating captures in the outer scope before opening a frame.
    fn walk_lambda(&mut self, node: Node) {
        let mut new_bindings = Vec::new();
        if let Some(captures) = node.child_by_field_name("captures") {
            let mut cursor = captures.walk();
            for item in captures.named_children(&mut cursor) {
                match item.kind() {
                    "identifier" => self.walk_node(item),
                    "lambda_capture_initializer" => {
                        if let Some(right) = item.child_by_field_name("right") {
                            self.walk_node(right);
                        }
                        if let Some(name) = item
                            .child_by_field_name("left")
                            .and_then(|left| self.node_text(left))
                        {
                            new_bindings.push(name.to_string());
                        }
                    }
                    "qualified_identifier" => self.walk_qualified(item),
                    _ => {}
                }
            }
        }

        self.frames.push(HashSet::new());
        for name in new_bindings {
            self.bind_name(name);
        }
        if let Some(template_list) = node.child_by_field_name("template_parameters") {
            self.collect_raw(template_list);
        }
        if let Some(declarator) = node.child_by_field_name("declarator") {
            self.walk_declarator(declarator);
        }
        if let Some(body) = node.child_by_field_name("body") {
            self.walk_node(body);
        }
        self.frames.pop();
    }

    /// walks a local `declaration`, checking external linkage and prototypes before binding locals.
    fn walk_declaration(&mut self, node: Node) {
        let is_extern = AlphaRenamer::has_extern(node, self.bytes);
        if let Some(type_node) = node.child_by_field_name("type") {
            self.walk_type(type_node);
        }
        if let Some(value) = node.child_by_field_name("value") {
            self.walk_node(value);
        }
        if let Some(default_value) = node.child_by_field_name("default_value") {
            self.walk_node(default_value);
        }
        let mut cursor = node.walk();
        for declarator in node.children_by_field_name("declarator", &mut cursor) {
            if is_extern || AlphaRenamer::has_function(declarator) {
                self.collect_raw(declarator);
            } else {
                self.bind_variable(declarator);
            }
        }
    }

    /// walks initializer expressions before binding declared variable names.
    fn bind_variable(&mut self, declarator: Node) {
        match declarator.kind() {
            "init_declarator" => {
                if let Some(value) = declarator.child_by_field_name("value") {
                    self.walk_node(value);
                }
                if let Some(inner) = declarator.child_by_field_name("declarator") {
                    self.bind_variable(inner);
                }
            }
            "array_declarator" => {
                if let Some(size) = declarator.child_by_field_name("size") {
                    self.walk_node(size);
                }
                if let Some(inner) = declarator.child_by_field_name("declarator") {
                    self.bind_variable(inner);
                }
            }
            "structured_binding_declarator" => {
                let mut cursor = declarator.walk();
                for child in declarator.named_children(&mut cursor) {
                    if child.kind() != "identifier" {
                        continue;
                    }
                    if let Some(name) = self.node_text(child) {
                        self.bind_name(name.to_string());
                    }
                }
            }
            _ => {
                let identifier = match AlphaRenamer::leaf_name(declarator) {
                    Some(found) => found,
                    None => return,
                };
                if let Some(name) = self.node_text(identifier) {
                    self.bind_name(name.to_string());
                }
            }
        }
    }

    /// walks type positions, marking all type identifiers as free.
    fn walk_type(&mut self, node: Node) {
        match node.kind() {
            "decltype" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.walk_node(child);
                }
            }
            "qualified_identifier" => self.walk_qualified(node),
            "template_type" => {
                if let Some(name) = node.child_by_field_name("name") {
                    self.collect_raw(name);
                }
                if let Some(arguments) = node.child_by_field_name("arguments") {
                    self.walk_arguments(arguments);
                }
            }
            "identifier" | "type_identifier" | "namespace_identifier" => {
                self.collect_raw(node);
            }
            _ => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.walk_type(child);
                }
            }
        }
    }

    /// walks a `qualified_identifier`, marking path and leaf identifiers free while tracing
    /// expressions inside template arguments and `decltype`.
    fn walk_qualified(&mut self, node: Node) {
        if let Some(scope_node) = node.child_by_field_name("scope") {
            match scope_node.kind() {
                "template_type" => {
                    if let Some(name) = scope_node.child_by_field_name("name") {
                        self.collect_raw(name);
                    }
                    if let Some(arguments) = scope_node.child_by_field_name("arguments") {
                        self.walk_arguments(arguments);
                    }
                }
                "decltype" => self.walk_type(scope_node),
                _ => self.collect_raw(scope_node),
            }
        }
        if let Some(name_node) = node.child_by_field_name("name") {
            match name_node.kind() {
                "qualified_identifier" => self.walk_qualified(name_node),
                "template_function" | "template_method" | "template_type" => {
                    if let Some(name) = name_node.child_by_field_name("name") {
                        self.collect_raw(name);
                    }
                    if let Some(arguments) = name_node.child_by_field_name("arguments") {
                        self.walk_arguments(arguments);
                    }
                }
                _ => self.collect_raw(name_node),
            }
        }
    }

    /// walks template argument lists.
    fn walk_arguments(&mut self, node: Node) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "type_descriptor" | "type_identifier" | "template_type" => self.walk_type(child),
                _ => self.walk_node(child),
            }
        }
    }

    /// marks all identifier-like descendants of `node` as free.
    fn collect_raw(&mut self, node: Node) {
        if matches!(
            node.kind(),
            "identifier" | "type_identifier" | "field_identifier" | "namespace_identifier"
        ) {
            if let Some(name) = self.node_text(node) {
                self.free_names.insert(name.to_string());
            }
            return;
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            self.collect_raw(child);
        }
    }
}

/// rewrites local variable and parameter bindings inside one function definition to minimal
/// scope-safe identifiers.
struct RenameWalker<'a> {
    /// UTF-8 bytes of the parsed source text.
    bytes: &'a [u8],

    /// identifiers that generated local names must never collide with.
    forbidden: HashSet<String>,

    /// active scope frames mapping original local names to renamed local names.
    frames: Vec<HashMap<String, String>>,

    /// renamed target identifiers currently occupied in active enclosing scopes.
    active_names: HashSet<String>,

    /// accumulated non-overlapping byte edits for this function.
    edits: Vec<TextEdit>,
}

impl<'a> RenameWalker<'a> {
    /// computes local variable and parameter edits across `function_node`.
    fn run(function_node: Node, bytes: &'a [u8], forbidden: HashSet<String>) -> Vec<TextEdit> {
        let mut walker = Self {
            bytes,
            forbidden,
            frames: Vec::new(),
            active_names: HashSet::new(),
            edits: Vec::new(),
        };
        walker.walk_function(function_node);
        walker.edits
    }

    /// returns trimmed UTF-8 text for `node`.
    fn node_text(&self, node: Node) -> Option<&'a str> {
        node.utf8_text(self.bytes).ok().map(str::trim)
    }

    /// pushes an empty lexical scope frame.
    fn push_frame(&mut self) {
        self.frames.push(HashMap::new());
    }

    /// pops the innermost scope frame and frees target names no longer active in outer frames.
    fn pop_frame(&mut self) {
        self.frames.pop();
        self.active_names.clear();
        for frame in &self.frames {
            for target in frame.values() {
                self.active_names.insert(target.clone());
            }
        }
    }

    /// looks up the active renamed identifier for `original_name`.
    fn lookup_name(&self, original_name: &str) -> Option<&str> {
        self.frames
            .iter()
            .rev()
            .find_map(|frame| frame.get(original_name).map(String::as_str))
    }

    /// allocates the shortest non-colliding identifier and records a binding edit when changed.
    fn bind_ident(&mut self, ident_node: Node) {
        let original_name = match self.node_text(ident_node) {
            Some(name) => name.to_string(),
            None => return,
        };
        if self.forbidden.contains(&original_name) {
            if let Some(frame) = self.frames.last_mut() {
                frame.insert(original_name.clone(), original_name);
            }
            return;
        }

        let new_name = self.pick_short();
        if new_name != original_name {
            self.edits.push(TextEdit {
                start_byte: ident_node.start_byte(),
                end_byte: ident_node.end_byte(),
                replacement: new_name.clone(),
            });
        }
        self.active_names.insert(new_name.clone());
        if let Some(frame) = self.frames.last_mut() {
            frame.insert(original_name, new_name);
        }
    }

    /// picks the next shortest valid identifier avoiding `forbidden` and `active_names`.
    fn pick_short(&self) -> String {
        let mut slot_index = 0usize;
        loop {
            let candidate = Self::encode_name(slot_index);
            if !self.forbidden.contains(&candidate) && !self.active_names.contains(&candidate) {
                return candidate;
            }
            slot_index += 1;
        }
    }

    /// maps `slot_index` to `a..=z`, `A..=Z`, and 2-character base-62 names.
    fn encode_name(slot_index: usize) -> String {
        let letter_count = ALPHA_LETTERS.len();
        let base_count = ALPHA_BASE.len();
        if slot_index < letter_count {
            return (ALPHA_LETTERS[slot_index] as char).to_string();
        }
        let after_one = slot_index - letter_count;
        let two_count = letter_count * base_count;
        if after_one < two_count {
            let first_char = ALPHA_LETTERS[after_one / base_count] as char;
            let second_char = ALPHA_BASE[after_one % base_count] as char;
            return format!("{first_char}{second_char}");
        }
        let overflow = after_one - two_count;
        format!("_{overflow}")
    }

    /// records a reference edit if `ident_node` resolves to a renamed local binding.
    fn rename_ref(&mut self, ident_node: Node) {
        let original_name = match self.node_text(ident_node) {
            Some(name) => name,
            None => return,
        };
        let target = match self.lookup_name(original_name) {
            Some(mapped) => mapped.to_string(),
            None => return,
        };
        if target != original_name {
            self.edits.push(TextEdit {
                start_byte: ident_node.start_byte(),
                end_byte: ident_node.end_byte(),
                replacement: target,
            });
        }
    }

    /// walks a `function_definition`, renaming its parameters and body locals.
    fn walk_function(&mut self, node: Node) {
        self.push_frame();
        if let Some(type_node) = node.child_by_field_name("type") {
            self.walk_type(type_node);
        }
        if let Some(declarator) = node.child_by_field_name("declarator") {
            self.walk_declarator(declarator);
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "field_initializer_list" => self.walk_initializers(child),
                "requires_clause" | "noexcept" | "compound_statement" | "try_statement" => {
                    self.walk_node(child);
                }
                _ => {}
            }
        }
        self.pop_frame();
    }

    /// walks a function declarator, binding parameter names and walking trailing return types.
    fn walk_declarator(&mut self, node: Node) {
        match node.kind() {
            "function_declarator" | "abstract_function_declarator" => {
                if let Some(inner) = node.child_by_field_name("declarator") {
                    self.walk_declarator(inner);
                }
                if let Some(parameters) = node.child_by_field_name("parameters") {
                    self.walk_parameters(parameters);
                }
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    match child.kind() {
                        "trailing_return_type" => self.walk_type(child),
                        "requires_clause" | "noexcept" => self.walk_node(child),
                        _ => {}
                    }
                }
            }
            "pointer_declarator" | "array_declarator" | "init_declarator" => {
                if let Some(inner) = node.child_by_field_name("declarator") {
                    self.walk_declarator(inner);
                }
            }
            "reference_declarator" | "parenthesized_declarator" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.walk_declarator(child);
                }
            }
            "operator_cast" => self.walk_type(node),
            "qualified_identifier" => self.walk_qualified(node),
            "template_function" | "template_method" => {
                if let Some(arguments) = node.child_by_field_name("arguments") {
                    self.walk_arguments(arguments);
                }
            }
            _ => {}
        }
    }

    /// binds each parameter declaration in `parameters`.
    fn walk_parameters(&mut self, parameters: Node) {
        let mut cursor = parameters.walk();
        for child in parameters.named_children(&mut cursor) {
            if !matches!(
                child.kind(),
                "parameter_declaration"
                    | "optional_parameter_declaration"
                    | "variadic_parameter_declaration"
            ) {
                continue;
            }
            if let Some(type_node) = child.child_by_field_name("type") {
                self.walk_type(type_node);
            }
            if let Some(default_value) = child.child_by_field_name("default_value") {
                self.walk_node(default_value);
            }
            let declarator = match child.child_by_field_name("declarator") {
                Some(found) => found,
                None => continue,
            };
            if let Some(identifier) = AlphaRenamer::leaf_name(declarator) {
                self.bind_ident(identifier);
            }
        }
    }

    /// walks constructor member initializer arguments without renaming member field names.
    fn walk_initializers(&mut self, node: Node) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if child.kind() == "field_initializer" {
                let mut inner = child.walk();
                for item in child.named_children(&mut inner) {
                    if item.kind() != "field_identifier" {
                        self.walk_node(item);
                    }
                }
            } else {
                self.walk_node(child);
            }
        }
    }

    /// walks a statement or expression node, rewriting bound local identifiers.
    fn walk_node(&mut self, node: Node) {
        match node.kind() {
            "comment"
            | "class_specifier"
            | "struct_specifier"
            | "union_specifier"
            | "enum_specifier"
            | "alias_declaration"
            | "type_definition"
            | "using_declaration"
            | "goto_statement"
            | "type_identifier"
            | "namespace_identifier"
            | "field_identifier" => {}
            "compound_statement" | "for_statement" | "if_statement" | "while_statement"
            | "switch_statement" | "do_statement" => {
                self.push_frame();
                self.walk_children(node);
                self.pop_frame();
            }
            "for_range_loop" => {
                self.push_frame();
                if let Some(init) = node.child_by_field_name("initializer") {
                    self.walk_node(init);
                }
                if let Some(type_node) = node.child_by_field_name("type") {
                    self.walk_type(type_node);
                }
                if let Some(right) = node.child_by_field_name("right") {
                    self.walk_node(right);
                }
                if let Some(declarator) = node.child_by_field_name("declarator") {
                    self.bind_variable(declarator);
                }
                if let Some(body) = node.child_by_field_name("body") {
                    self.walk_node(body);
                }
                self.pop_frame();
            }
            "catch_clause" => {
                self.push_frame();
                if let Some(parameters) = node.child_by_field_name("parameters") {
                    self.walk_parameters(parameters);
                }
                if let Some(body) = node.child_by_field_name("body") {
                    self.walk_node(body);
                }
                self.pop_frame();
            }
            "lambda_expression" => self.walk_lambda(node),
            "declaration" => self.walk_declaration(node),
            "field_expression" => {
                if let Some(argument) = node.child_by_field_name("argument") {
                    self.walk_node(argument);
                }
            }
            "initializer_pair" => {
                if let Some(value) = node.child_by_field_name("value") {
                    self.walk_node(value);
                }
            }
            "qualified_identifier" => self.walk_qualified(node),
            "template_function" | "template_method" | "template_type" => {
                if let Some(arguments) = node.child_by_field_name("arguments") {
                    self.walk_arguments(arguments);
                }
            }
            "type_descriptor" => self.walk_type(node),
            "sizeof_expression" | "cast_expression" | "new_expression" => {
                if let Some(type_node) = node.child_by_field_name("type") {
                    self.walk_type(type_node);
                }
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if Some(child) != node.child_by_field_name("type") {
                        self.walk_node(child);
                    }
                }
            }
            "labeled_statement" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() != "statement_identifier" {
                        self.walk_node(child);
                    }
                }
            }
            "identifier" => self.rename_ref(node),
            _ => self.walk_children(node),
        }
    }

    /// walks all named children of `node`.
    fn walk_children(&mut self, node: Node) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            self.walk_node(child);
        }
    }

    /// walks a `lambda_expression`, updating capture references before binding init captures and
    /// lambda parameters.
    fn walk_lambda(&mut self, node: Node) {
        let mut init_captures = Vec::new();
        if let Some(captures) = node.child_by_field_name("captures") {
            let mut cursor = captures.walk();
            for item in captures.named_children(&mut cursor) {
                match item.kind() {
                    "identifier" => self.rename_ref(item),
                    "lambda_capture_initializer" => {
                        if let Some(right) = item.child_by_field_name("right") {
                            self.walk_node(right);
                        }
                        if let Some(left) = item.child_by_field_name("left") {
                            init_captures.push(left);
                        }
                    }
                    "qualified_identifier" => self.walk_qualified(item),
                    _ => {}
                }
            }
        }

        self.push_frame();
        for left in init_captures {
            self.bind_ident(left);
        }
        if let Some(declarator) = node.child_by_field_name("declarator") {
            self.walk_declarator(declarator);
        }
        if let Some(body) = node.child_by_field_name("body") {
            self.walk_node(body);
        }
        self.pop_frame();
    }

    /// walks a local declaration, skipping external declarations and function prototypes.
    fn walk_declaration(&mut self, node: Node) {
        if AlphaRenamer::has_extern(node, self.bytes) {
            return;
        }
        if let Some(type_node) = node.child_by_field_name("type") {
            self.walk_type(type_node);
        }
        if let Some(value) = node.child_by_field_name("value") {
            self.walk_node(value);
        }
        if let Some(default_value) = node.child_by_field_name("default_value") {
            self.walk_node(default_value);
        }
        let mut cursor = node.walk();
        for declarator in node.children_by_field_name("declarator", &mut cursor) {
            if !AlphaRenamer::has_function(declarator) {
                self.bind_variable(declarator);
            }
        }
    }

    /// walks initializers before binding declared local variable identifiers.
    fn bind_variable(&mut self, declarator: Node) {
        match declarator.kind() {
            "init_declarator" => {
                if let Some(value) = declarator.child_by_field_name("value") {
                    self.walk_node(value);
                }
                if let Some(inner) = declarator.child_by_field_name("declarator") {
                    self.bind_variable(inner);
                }
            }
            "array_declarator" => {
                if let Some(size) = declarator.child_by_field_name("size") {
                    self.walk_node(size);
                }
                if let Some(inner) = declarator.child_by_field_name("declarator") {
                    self.bind_variable(inner);
                }
            }
            "structured_binding_declarator" => {
                let mut cursor = declarator.walk();
                for child in declarator.named_children(&mut cursor) {
                    if child.kind() == "identifier" {
                        self.bind_ident(child);
                    }
                }
            }
            _ => {
                if let Some(identifier) = AlphaRenamer::leaf_name(declarator) {
                    self.bind_ident(identifier);
                }
            }
        }
    }

    /// walks type positions, rewriting expressions inside `decltype` and template arguments.
    fn walk_type(&mut self, node: Node) {
        match node.kind() {
            "decltype" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.walk_node(child);
                }
            }
            "qualified_identifier" => self.walk_qualified(node),
            "template_type" => {
                if let Some(arguments) = node.child_by_field_name("arguments") {
                    self.walk_arguments(arguments);
                }
            }
            "identifier" | "type_identifier" | "namespace_identifier" => {}
            _ => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.walk_type(child);
                }
            }
        }
    }

    /// walks `qualified_identifier` components, rewriting only expressions inside template
    /// arguments and `decltype` scopes.
    fn walk_qualified(&mut self, node: Node) {
        if let Some(scope_node) = node.child_by_field_name("scope") {
            match scope_node.kind() {
                "template_type" => {
                    if let Some(arguments) = scope_node.child_by_field_name("arguments") {
                        self.walk_arguments(arguments);
                    }
                }
                "decltype" => self.walk_type(scope_node),
                _ => {}
            }
        }
        if let Some(name_node) = node.child_by_field_name("name") {
            match name_node.kind() {
                "qualified_identifier" => self.walk_qualified(name_node),
                "template_function" | "template_method" | "template_type" => {
                    if let Some(arguments) = name_node.child_by_field_name("arguments") {
                        self.walk_arguments(arguments);
                    }
                }
                _ => {}
            }
        }
    }

    /// walks template argument lists.
    fn walk_arguments(&mut self, node: Node) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "type_descriptor" | "type_identifier" | "template_type" => self.walk_type(child),
                _ => self.walk_node(child),
            }
        }
    }
}

/// performs scope-safe AST alpha-renaming of local variables and function parameters.
pub(super) struct AlphaRenamer;

impl AlphaRenamer {
    /// renames local variables and parameters in valid functions across disjoint scopes while
    /// avoiding collisions with preprocessor symbols, keywords, members, and free identifiers.
    pub(super) fn rename(source: &str) -> String {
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
        let directive_info = Self::scan_preproc(source);
        let mut functions = Vec::new();
        Self::collect_functions(tree.root_node(), &mut functions);

        let mut edits = Vec::new();
        for function_node in functions {
            if function_node.has_error() || Self::has_preproc(function_node) {
                continue;
            }
            if Self::uses_macro(function_node, bytes, &directive_info.unsafe_macros) {
                continue;
            }
            let mut forbidden = FreeCollector::collect(function_node, bytes);
            forbidden.extend(directive_info.words.iter().cloned());
            for keyword in PREPROC_PROTECTED {
                forbidden.insert((*keyword).to_string());
            }
            for keyword in CONSERVATIVE_RESERVED {
                forbidden.insert((*keyword).to_string());
            }
            edits.extend(RenameWalker::run(function_node, bytes, forbidden));
        }

        Self::apply_edits(source, edits)
    }

    /// collects identifiers appearing in preprocessor directives and `#define` macros using `#`/`##`.
    fn scan_preproc(source: &str) -> DirectiveInfo {
        let mut info = DirectiveInfo::default();
        let tokens = Minifier::lex_cpp(source);
        for token in tokens {
            let line = match token {
                Token::Preproc(line) => line,
                _ => continue,
            };
            Self::extract_directive(&line, &mut info);
        }
        info
    }

    /// extracts directive words and stringification/pasting macro names from one preprocessor line.
    fn extract_directive(line: &str, info: &mut DirectiveInfo) {
        let trimmed = Minifier::skip_ws(line);
        let after_hash = match trimmed.strip_prefix(HASH) {
            Some(rest) => Minifier::skip_ws(rest),
            None => return,
        };
        let end_index = after_hash
            .find(|character: char| !LexUtil::is_ident(character))
            .unwrap_or(after_hash.len());
        let directive = &after_hash[..end_index];
        let is_include = matches!(directive, "include" | "include_next");
        let tail = &after_hash[end_index..];

        if directive == "define" {
            let after_define = tail.trim_start_matches([' ', '\t']);
            let name_end = after_define
                .find(|character: char| !LexUtil::is_ident(character))
                .unwrap_or(after_define.len());
            let macro_name = &after_define[..name_end];
            let body = &after_define[name_end..];
            if !macro_name.is_empty() && body.contains(HASH) {
                info.unsafe_macros.insert(macro_name.to_string());
            }
        }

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
            if is_include && in_angle {
                if character == '>' {
                    in_angle = false;
                }
                continue;
            }
            if character == QUOTE {
                if !current.is_empty() {
                    info.words.insert(current.clone());
                    current.clear();
                }
                in_string = true;
                continue;
            }
            if is_include && character == '<' {
                if !current.is_empty() {
                    info.words.insert(current.clone());
                    current.clear();
                }
                in_angle = true;
                continue;
            }
            if LexUtil::is_ident(character) {
                current.push(character);
            } else if !current.is_empty() {
                info.words.insert(current.clone());
                current.clear();
            }
        }
        if !current.is_empty() {
            info.words.insert(current);
        }
    }

    /// collects top-level, namespace, template, and class `function_definition` nodes without
    /// descending into function bodies for nested definitions.
    fn collect_functions<'a>(node: Node<'a>, functions: &mut Vec<Node<'a>>) {
        if node.kind() == "function_definition" {
            functions.push(node);
            return;
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            Self::collect_functions(child, functions);
        }
    }

    /// returns whether `node` contains any preprocessor conditional or macro definition inside it.
    fn has_preproc(node: Node) -> bool {
        if node.kind().starts_with("preproc_") {
            return true;
        }
        let mut cursor = node.walk();
        node.named_children(&mut cursor).any(Self::has_preproc)
    }

    /// returns whether `node` references any macro name listed in `unsafe_macros`.
    fn uses_macro(node: Node, bytes: &[u8], unsafe_macros: &HashSet<String>) -> bool {
        if unsafe_macros.is_empty() {
            return false;
        }
        if node.kind() == "identifier" {
            let text = match node.utf8_text(bytes) {
                Ok(text) => text.trim(),
                Err(_) => return false,
            };
            if unsafe_macros.contains(text) {
                return true;
            }
        }
        let mut cursor = node.walk();
        node.named_children(&mut cursor)
            .any(|child| Self::uses_macro(child, bytes, unsafe_macros))
    }

    /// returns whether `decl_node` carries an `extern` storage-class specifier.
    fn has_extern(decl_node: Node, bytes: &[u8]) -> bool {
        let mut cursor = decl_node.walk();
        for child in decl_node.named_children(&mut cursor) {
            if child.kind() == "storage_class_specifier"
                && child
                    .utf8_text(bytes)
                    .is_ok_and(|text| text.trim() == "extern")
            {
                return true;
            }
        }
        false
    }

    /// returns whether `declarator` is a function declarator rather than a variable or pointer field.
    fn has_function(declarator: Node) -> bool {
        match declarator.kind() {
            "function_declarator" => {
                if let Some(inner) = declarator.child_by_field_name("declarator") {
                    return inner.kind() != "parenthesized_declarator";
                }
                true
            }
            "pointer_declarator" | "reference_declarator" => {
                let mut cursor = declarator.walk();
                declarator
                    .named_children(&mut cursor)
                    .any(Self::has_function)
            }
            _ => false,
        }
    }

    /// extracts the innermost `identifier` node from a variable or parameter declarator.
    fn leaf_name(declarator: Node) -> Option<Node> {
        match declarator.kind() {
            "identifier" => Some(declarator),
            "init_declarator" | "pointer_declarator" | "array_declarator" => declarator
                .child_by_field_name("declarator")
                .and_then(Self::leaf_name),
            "reference_declarator" | "parenthesized_declarator" => {
                let mut cursor = declarator.walk();
                for child in declarator.named_children(&mut cursor) {
                    if let Some(found) = Self::leaf_name(child) {
                        return Some(found);
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// applies non-overlapping edits to `source` in reverse byte-offset order.
    fn apply_edits(source: &str, mut edits: Vec<TextEdit>) -> String {
        if edits.is_empty() {
            return source.to_string();
        }
        edits.sort_by(|left, right| {
            right
                .start_byte
                .cmp(&left.start_byte)
                .then_with(|| right.end_byte.cmp(&left.end_byte))
        });

        let mut output = source.to_string();
        let mut last_start = usize::MAX;
        for edit in edits {
            if edit.end_byte > last_start || edit.end_byte > output.len() {
                continue;
            }
            output.replace_range(edit.start_byte..edit.end_byte, &edit.replacement);
            last_start = edit.start_byte;
        }
        output
    }
}
