// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-20

//! tree-sitter ast and symbol analysis helpers.

use super::scope::{BlockRefs, ScopeWalker, ScopedRef};
use super::*;
use std::collections::HashSet;

/// method names implementing standard STL, range, or structured-binding protocols.
const PROTOCOL_METHODS: &[&str] = &[
    "begin", "end", "cbegin", "cend", "rbegin", "rend", "size", "empty", "swap", "get", "data",
];

/// syntactic parameter count interval `(min, max)` for a C++ function or template.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ArityRange {
    /// minimum required argument count (excluding defaulted parameters and variadic packs).
    pub min: usize,

    /// maximum accepted argument count, or `None` for C varargs or parameter packs.
    pub max: Option<usize>,
}

impl ArityRange {
    /// returns whether a direct call with `count` arguments falls within this range.
    pub(super) fn matches(&self, count: usize) -> bool {
        count >= self.min && self.max.is_none_or(|upper| count <= upper)
    }
}

/// classification of a C++ `using` declaration or `using namespace` directive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum UsingKind {
    /// shakeable declaration importing a single symbol (`using ns::sym;`).
    Declaration {
        /// unqualified alias name introduced in the enclosing scope.
        alias: String,
        /// qualified target symbol imported by the declaration.
        target: ScopedRef,
    },
    /// directive importing an entire namespace (`using namespace ns;`).
    Directive {
        /// namespace path segments imported into scope.
        namespace: Vec<String>,
    },
}

/// byte span and semantic metadata for a member inside a struct or class body.
#[derive(Debug, Clone)]
pub(crate) struct MemberSpan {
    /// inclusive start byte offset in the parsed source buffer.
    pub start: usize,

    /// exclusive end byte offset in the parsed source buffer including trailing semicolon.
    pub end: usize,

    /// member identifier or operator name when applicable.
    pub name: Option<String>,

    /// whether this member is a method declaration or definition.
    pub is_method: bool,

    /// whether this member is a non-method data field, nested type, friend, or `static_assert`.
    pub is_data: bool,

    /// whether this method is `virtual`, `override`, `final`, or pure virtual.
    pub is_virtual: bool,

    /// whether this member is unconditionally kept (fields, ctors, dtors, conversion ops,
    /// assignment `operator=`, friends, static data, directives, static_assert).
    pub is_special: bool,

    /// whether this method matches an STL, range, or tuple protocol name.
    pub is_protocol: bool,

    /// whether this member defines an overloaded operator.
    pub is_operator: bool,

    /// bare operator symbol token when `is_operator` is true.
    pub op_token: Option<String>,

    /// signature-only references (or full references for non-method members).
    pub refs: BlockRefs,

    /// full body references scanned once this member survives.
    pub body_refs: BlockRefs,
}

/// semantic classification of an extracted top-level declaration or preprocessor directive.
#[derive(Debug, Clone)]
pub(crate) enum BlockKind {
    /// ordinary function, variable, class, struct, enum, or type alias declaration.
    Regular,
    /// free or out-of-line overloaded operator declaration or definition.
    Operator {
        /// bare operator symbol token (e.g. `+`, `<<`, `()`).
        token: Option<String>,
        /// signature-only references used to decide operator liveness.
        sig_refs: Box<BlockRefs>,
        /// full body references queued once the operator becomes live.
        body_refs: Box<BlockRefs>,
    },
    /// shakeable `using ns::sym;` declaration.
    UsingDecl {
        /// unqualified name introduced by the declaration.
        alias: String,
        /// qualified target symbol imported by the declaration.
        target: ScopedRef,
    },
    /// `using namespace ns;` directive.
    UsingDir {
        /// target namespace path segments.
        namespace: Vec<String>,
    },
    /// `namespace alias = target::ns;` definition.
    NamespaceAlias {
        /// alias identifier introduced in the enclosing scope.
        alias: String,
        /// target namespace path segments.
        target: Vec<String>,
    },
    /// C++20 `concept` definition.
    Concept {
        /// declared concept identifier.
        name: String,
    },
    /// explicit or partial template specialization.
    Specialization {
        /// primary template identifier or qualified path.
        primary: ScopedRef,
        /// concrete type or value references appearing in specialization arguments.
        arg_types: Vec<ScopedRef>,
    },
    /// `#define` preprocessor macro definition.
    MacroDef {
        /// defined macro name.
        name: String,
    },
    /// `#undef` preprocessor macro undefinition.
    MacroUndef {
        /// undefined macro name.
        name: String,
    },
    /// non-macro preprocessor directive (`#pragma`, `#error`, conditional blocks, etc.).
    Directive,
}

impl BundleUtilities {
    /// checks whether `name` is an STL, range, or tuple protocol method name.
    pub(super) fn is_protocol(name: &str) -> bool {
        PROTOCOL_METHODS.contains(&name)
    }

    /// checks whether `node` defines a class, struct, enum, union, or type alias.
    pub(super) fn is_typename(node: Node) -> bool {
        match node.kind() {
            "class_specifier" | "struct_specifier" | "enum_specifier" | "union_specifier"
            | "alias_declaration" | "type_definition" => true,
            "template_declaration" => {
                let mut cursor = node.walk();
                node.named_children(&mut cursor)
                    .filter(|child| child.kind() != "template_parameter_list")
                    .any(Self::is_typename)
            }
            _ => false,
        }
    }

    /// collects signature references from a class or struct header (template params,
    /// constraints, and base classes) while skipping member declarations inside its body.
    pub(super) fn class_header(node: Node, source: &[u8]) -> BlockRefs {
        let mut refs = BlockRefs::default();
        match node.kind() {
            "template_declaration" => {
                refs.extend(ScopeWalker::collect_signature(node, source));
                if let Some(record) = Self::unwrap_record(node) {
                    let mut cursor = record.walk();
                    for child in record.named_children(&mut cursor) {
                        if child.kind() == "base_class_clause" {
                            refs.extend(ScopeWalker::collect_body(child, source));
                        }
                    }
                }
            }
            "struct_specifier" | "class_specifier" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() == "base_class_clause" {
                        refs.extend(ScopeWalker::collect_body(child, source));
                    }
                }
            }
            _ => {}
        }
        refs
    }

    /// restores the delimiter style around an unresolved include target.
    pub(super) fn format_include(path: &str, is_quote: bool) -> String {
        if is_quote {
            format!("\"{path}\"")
        } else {
            format!("<{path}>")
        }
    }

    /// recognizes a standard include guard without an alternate branch and returns its definition.
    pub(super) fn include_guard<'a>(node: Node<'a>, source: &[u8]) -> Option<Node<'a>> {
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

    /// identifies operator overload declarations in the syntax tree.
    pub(super) fn has_operator(node: Node) -> bool {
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
            "function_definition" | "declaration" | "field_declaration" => {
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

    /// extracts the bare operator symbol for an overloaded operator declaration.
    pub(super) fn operator_token(node: Node, source: &[u8]) -> Option<String> {
        let op_node = Self::find_operator(node)?;
        let raw = op_node.utf8_text(source).ok()?;
        Some(ScopeWalker::op_symbol(raw))
    }

    /// locates the declared `operator_name` node within a declaration or template declarator.
    fn find_operator<'a>(node: Node<'a>) -> Option<Node<'a>> {
        match node.kind() {
            "operator_name" => Some(node),
            "template_declaration" => {
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    if child.kind() != "template_parameter_list"
                        && child.kind() != "template"
                        && let Some(found) = Self::find_operator(child)
                    {
                        return Some(found);
                    }
                }
                None
            }
            "function_definition" | "declaration" | "field_declaration" => {
                let mut cursor = node.walk();
                for decl in node.children_by_field_name("declarator", &mut cursor) {
                    if let Some(found) = Self::find_operator(decl) {
                        return Some(found);
                    }
                }
                None
            }
            "init_declarator"
            | "function_declarator"
            | "pointer_declarator"
            | "array_declarator" => node
                .child_by_field_name("declarator")
                .and_then(Self::find_operator),
            "reference_declarator" | "parenthesized_declarator" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if let Some(found) = Self::find_operator(child) {
                        return Some(found);
                    }
                }
                None
            }
            "qualified_identifier" | "template_function" | "template_method" => {
                let mut cursor = node.walk();
                let mut last = None;
                for name_node in node.children_by_field_name("name", &mut cursor) {
                    if name_node.is_named() {
                        last = Some(name_node);
                    }
                }
                last.and_then(Self::find_operator)
            }
            _ => None,
        }
    }

    /// extracts all symbol names declared or defined by node.
    pub(super) fn declared_symbols(node: Node, source: &[u8]) -> Vec<String> {
        let mut symbols = Vec::new();

        let field_text = |target: Node, field: &str, bytes: &[u8]| {
            let field_node = target.child_by_field_name(field)?;

            let text = field_node.utf8_text(bytes).ok()?;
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
            "concept_definition" => {
                if let Some(symbol) = field_text(node, "name", source) {
                    symbols.push(symbol);
                }
            }
            "using_declaration" => {
                if let Some(UsingKind::Declaration { alias, .. }) = Self::parse_using(node, source)
                {
                    symbols.push(alias);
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
            "enum_specifier" => {
                if let Some(symbol) = field_text(node, "name", source) {
                    symbols.push(symbol);
                }
                let mut cursor = node.walk();
                let is_scoped = node
                    .children(&mut cursor)
                    .any(|child| !child.is_named() && matches!(child.kind(), "class" | "struct"));
                if !is_scoped && let Some(body) = node.child_by_field_name("body") {
                    let mut enum_cursor = body.walk();
                    for entry in body.named_children(&mut enum_cursor) {
                        if entry.kind() == "enumerator"
                            && let Some(ident) = field_text(entry, "name", source)
                        {
                            symbols.push(ident);
                        }
                    }
                }
            }
            "class_specifier" | "struct_specifier" | "union_specifier" | "alias_declaration" => {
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

    /// recursively unwraps C++ declarators and qualified names to extract the core symbol name.
    pub(super) fn extract_core(node: Node, source: &[u8]) -> Option<String> {
        match node.kind() {
            "identifier" | "type_identifier" | "field_identifier" | "destructor_name"
            | "operator_name" => node.utf8_text(source).ok().map(|text| text.to_string()),
            "qualified_identifier" | "template_function" | "template_method" => {
                let mut cursor = node.walk();
                let mut last = None;
                for name_node in node.children_by_field_name("name", &mut cursor) {
                    if name_node.is_named() {
                        last = Some(name_node);
                    }
                }
                last.and_then(|name| Self::extract_core(name, source))
            }
            "init_declarator"
            | "function_declarator"
            | "pointer_declarator"
            | "array_declarator" => node
                .child_by_field_name("declarator")
                .and_then(|declarator| Self::extract_core(declarator, source)),
            "variadic_declarator" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if let Some(name) = Self::extract_core(child, source) {
                        return Some(name);
                    }
                }
                None
            }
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

    /// collects all identifier, type, namespace, operator, and macro-argument references under
    /// node.
    #[allow(dead_code)]
    pub(super) fn referenced_symbols(node: Node, source: &[u8]) -> HashSet<String> {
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

    /// distinguishes operator declarations from references by walking enclosing declarators.
    pub(super) fn declared_op(node: Node) -> bool {
        let mut child = node;
        while let Some(parent) = child.parent() {
            match parent.kind() {
                "function_definition" | "declaration" | "field_declaration" => {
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
                    let mut cursor = parent.walk();
                    let matches_name = parent
                        .children_by_field_name("name", &mut cursor)
                        .any(|name| name.id() == child.id());
                    if !matches_name {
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

    /// scans raw preprocessor text for identifier words and inserts them into refs.
    pub(super) fn extract_idents(text: &str, refs: &mut HashSet<String>) {
        let mut current_word = String::new();
        for character in text.chars() {
            if LexUtil::is_ident(character) {
                current_word.push(character);
            } else if !current_word.is_empty() {
                Self::push_ident(&current_word, refs);
                current_word.clear();
            }
        }

        if !current_word.is_empty() {
            Self::push_ident(&current_word, refs);
        }
    }

    /// inserts word into refs when it begins with an alphabetic character or underscore.
    pub(super) fn push_ident(word: &str, refs: &mut HashSet<String>) {
        match word.chars().next() {
            Some(first) if first.is_alphabetic() || first == UNDERSCORE => {
                refs.insert(word.to_string());
            }
            _ => {}
        }
    }

    /// extracts namespace path segments and per-segment `inline` flags for a
    /// `namespace_definition`.
    pub(super) fn namespace_path(node: Node, source: &[u8]) -> (Vec<String>, Vec<bool>) {
        let mut segments = Vec::new();
        let mut inline_mask = Vec::new();
        let mut root_inline = false;
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if !child.is_named() && child.kind() == "inline" {
                root_inline = true;
            }
        }

        match node.child_by_field_name("name") {
            Some(name_node) => match name_node.kind() {
                "namespace_identifier" => {
                    let text = name_node
                        .utf8_text(source)
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    segments.push(text);
                    inline_mask.push(root_inline);
                }
                "nested_namespace_specifier" => {
                    Self::collect_nested(
                        name_node,
                        source,
                        root_inline,
                        &mut segments,
                        &mut inline_mask,
                    );
                }
                _ => {
                    segments.push(String::new());
                    inline_mask.push(false);
                }
            },
            None => {
                segments.push(String::new());
                inline_mask.push(false);
            }
        }
        (segments, inline_mask)
    }

    /// flattens a `nested_namespace_specifier` into ordered segments and `inline` flags.
    fn collect_nested(
        node: Node,
        source: &[u8],
        first_inline: bool,
        segments: &mut Vec<String>,
        inline_mask: &mut Vec<bool>,
    ) {
        let mut pending_inline = first_inline;
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if !child.is_named() {
                if child.kind() == "inline" {
                    pending_inline = true;
                }
                continue;
            }
            match child.kind() {
                "namespace_identifier" => {
                    let text = child
                        .utf8_text(source)
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    segments.push(text);
                    inline_mask.push(pending_inline);
                    pending_inline = false;
                }
                "nested_namespace_specifier" => {
                    Self::collect_nested(child, source, pending_inline, segments, inline_mask);
                    pending_inline = false;
                }
                _ => {}
            }
        }
    }

    /// parses a `namespace_alias_definition` (`namespace st = algo::segtree;`) into
    /// `(alias, target_segments)`.
    pub(super) fn namespace_alias(node: Node, source: &[u8]) -> Option<(String, Vec<String>)> {
        if node.kind() != "namespace_alias_definition" {
            return None;
        }
        let alias_node = node.child_by_field_name("name")?;
        let alias = alias_node.utf8_text(source).ok()?.trim().to_string();
        let mut target = Vec::new();
        let mut mask = Vec::new();
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if child.id() == alias_node.id() {
                continue;
            }
            match child.kind() {
                "namespace_identifier" => {
                    let text = child.utf8_text(source).ok()?.trim().to_string();
                    target.push(text);
                }
                "nested_namespace_specifier" => {
                    Self::collect_nested(child, source, false, &mut target, &mut mask);
                }
                _ => {}
            }
        }
        if target.is_empty() {
            None
        } else {
            Some((alias, target))
        }
    }

    /// classifies a `using_declaration` into a `UsingKind::Declaration` or
    /// `UsingKind::Directive`.
    pub(super) fn parse_using(node: Node, source: &[u8]) -> Option<UsingKind> {
        if node.kind() != "using_declaration" {
            return None;
        }
        let mut raw_cursor = node.walk();
        let is_dir = node
            .children(&mut raw_cursor)
            .any(|child| !child.is_named() && child.kind() == "namespace");
        let mut cursor = node.walk();
        let target_node = node
            .named_children(&mut cursor)
            .find(|child| matches!(child.kind(), "identifier" | "qualified_identifier"))?;
        let scoped = ScopeWalker::parse_scoped(target_node, source)?;
        if is_dir {
            let mut namespace = scoped.path;
            namespace.push(scoped.name);
            Some(UsingKind::Directive { namespace })
        } else {
            let alias = scoped.name.clone();
            Some(UsingKind::Declaration {
                alias,
                target: scoped,
            })
        }
    }

    /// extracts the syntactic `ArityRange` for a function definition, function prototype, or
    /// function template.
    pub(super) fn extract_arity(node: Node, source: &[u8]) -> Option<ArityRange> {
        let param_list = Self::find_params(node)?;
        let mut min_arity = 0usize;
        let mut max_arity = 0usize;
        let mut unbounded = false;
        let mut param_nodes = Vec::new();

        let mut cursor = param_list.walk();
        for child in param_list.children(&mut cursor) {
            if !child.is_named() {
                if child.kind() == "..." {
                    unbounded = true;
                }
                continue;
            }
            if child.kind() != "comment" {
                param_nodes.push(child);
            }
        }

        if param_nodes.len() == 1 && !unbounded {
            let only = param_nodes[0];
            if only.kind() == "parameter_declaration"
                && only.child_by_field_name("declarator").is_none()
                && let Some(type_node) = only.child_by_field_name("type")
                && type_node.kind() == "primitive_type"
                && type_node.utf8_text(source).ok().map(str::trim) == Some("void")
            {
                return Some(ArityRange {
                    min: 0,
                    max: Some(0),
                });
            }
        }

        for param in param_nodes {
            match param.kind() {
                "optional_parameter_declaration" => {
                    max_arity += 1;
                }
                "variadic_parameter_declaration" => {
                    unbounded = true;
                }
                "parameter_declaration" => {
                    if Self::has_pack(param) {
                        unbounded = true;
                    } else {
                        min_arity += 1;
                        max_arity += 1;
                    }
                }
                _ => {}
            }
        }

        Some(ArityRange {
            min: min_arity,
            max: if unbounded { None } else { Some(max_arity) },
        })
    }

    /// locates the top-level `parameter_list` of a function or function template declarator.
    fn find_params<'a>(node: Node<'a>) -> Option<Node<'a>> {
        match node.kind() {
            "template_declaration" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() != "template_parameter_list"
                        && let Some(params) = Self::find_params(child)
                    {
                        return Some(params);
                    }
                }
                None
            }
            "function_definition" => node
                .child_by_field_name("declarator")
                .and_then(Self::decl_params),
            "declaration" | "field_declaration" => {
                let mut cursor = node.walk();
                for decl in node.children_by_field_name("declarator", &mut cursor) {
                    if let Some(params) = Self::decl_params(decl) {
                        return Some(params);
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// extracts `parameter_list` from a declarator chain when the declarator defines a function.
    fn decl_params<'a>(decl: Node<'a>) -> Option<Node<'a>> {
        match decl.kind() {
            "function_declarator" => {
                if let Some(inner) = decl.child_by_field_name("declarator")
                    && inner.kind() == "parenthesized_declarator"
                {
                    return None;
                }
                decl.child_by_field_name("parameters")
            }
            "pointer_declarator" | "reference_declarator" | "init_declarator" => {
                let mut cursor = decl.walk();
                for child in decl.named_children(&mut cursor) {
                    if let Some(params) = Self::decl_params(child) {
                        return Some(params);
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// returns whether `node` contains a C++ parameter pack expansion (`...`).
    fn has_pack(node: Node) -> bool {
        if matches!(
            node.kind(),
            "parameter_pack_expansion" | "variadic_declarator" | "abstract_variadic_declarator"
        ) {
            return true;
        }
        let mut cursor = node.walk();
        node.named_children(&mut cursor).any(Self::has_pack)
    }

    /// returns whether a top-level entry declaration must be retained unconditionally as a
    /// reachability root (`main`, `static_assert`, `#pragma`, constructor/destructor attributes,
    /// or non-trivial / non-`constexpr` dynamic global initializers).
    pub(super) fn is_root(node: Node, source: &[u8]) -> bool {
        match node.kind() {
            "static_assert_declaration" => true,
            "preproc_call" => true,
            "function_definition" | "declaration" => {
                if Self::has_rootattr(node, source) {
                    return true;
                }
                if Self::declared_symbols(node, source)
                    .iter()
                    .any(|sym| sym == "main" || Self::is_allocop(sym))
                {
                    return true;
                }
                if node.kind() == "declaration" && Self::find_params(node).is_none() {
                    return Self::has_dyninit(node, source);
                }
                false
            }
            "template_declaration" => {
                let mut cursor = node.walk();
                node.named_children(&mut cursor)
                    .filter(|child| child.kind() != "template_parameter_list")
                    .any(|child| Self::is_root(child, source))
            }
            _ => false,
        }
    }

    /// checks whether `sym` names a global replaceable `operator new` or `operator delete`.
    fn is_allocop(sym: &str) -> bool {
        let compact: String = sym
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect();
        matches!(
            compact.as_str(),
            "operatornew" | "operatornew[]" | "operatordelete" | "operatordelete[]"
        )
    }

    /// checks whether `node` carries a `constructor`, `destructor`, or `init_priority` attribute.
    fn has_rootattr(node: Node, source: &[u8]) -> bool {
        if matches!(node.kind(), "attribute_specifier" | "attribute_declaration")
            && let Ok(text) = node.utf8_text(source)
            && (text.contains("constructor")
                || text.contains("destructor")
                || text.contains("init_priority"))
        {
            return true;
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if !matches!(
                child.kind(),
                "compound_statement" | "field_declaration_list"
            ) && Self::has_rootattr(child, source)
            {
                return true;
            }
        }
        false
    }

    /// returns whether a global variable declaration has a non-`constexpr` dynamic initializer
    /// (call expression, lambda, constructor argument list, or inline class type instance).
    fn has_dyninit(node: Node, source: &[u8]) -> bool {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if matches!(
                child.kind(),
                "storage_class_specifier" | "type_qualifier" | "primitive_type"
            ) && let Ok(text) = child.utf8_text(source)
                && matches!(text.trim(), "constexpr" | "constinit" | "extern")
            {
                return false;
            }
        }

        let mut decl_cursor = node.walk();
        let mut has_decl = false;
        let mut init_nodes = Vec::new();
        for decl in node.children_by_field_name("declarator", &mut decl_cursor) {
            has_decl = true;
            if decl.kind() == "init_declarator"
                && let Some(val) = decl.child_by_field_name("value")
            {
                init_nodes.push(val);
            }
        }

        if let Some(val) = node.child_by_field_name("value") {
            init_nodes.push(val);
        }

        if !has_decl {
            return false;
        }

        if let Some(type_node) = node.child_by_field_name("type")
            && matches!(type_node.kind(), "struct_specifier" | "class_specifier")
        {
            return true;
        }

        for init in init_nodes {
            if Self::is_dynamicexpr(init) {
                return true;
            }
        }
        false
    }

    /// detects runtime calls, lambdas, allocations, or constructor argument lists in an
    /// initializer expression.
    fn is_dynamicexpr(node: Node) -> bool {
        match node.kind() {
            "call_expression" | "lambda_expression" | "new_expression" | "argument_list" => true,
            "number_literal" | "string_literal" | "char_literal" | "raw_string_literal"
            | "true" | "false" | "null" => false,
            _ => {
                let mut cursor = node.walk();
                node.named_children(&mut cursor).any(Self::is_dynamicexpr)
            }
        }
    }

    /// extracts the owning type qualifier of an out-of-line method definition or declaration
    /// (e.g. `Point::print_debug` yields `Point`).
    pub(super) fn extract_owner(node: Node, source: &[u8]) -> Option<ScopedRef> {
        let decl = Self::outer_declarator(node)?;
        let qual = Self::find_qual(decl)?;
        let scope_node = qual.child_by_field_name("scope")?;
        let mut owner = ScopeWalker::parse_scoped(scope_node, source)?;
        if let Some(leaf) = Self::first_leaf(qual)
            && leaf.kind() == "qualified_identifier"
        {
            return Self::nested_owner(qual, source);
        }
        if Self::colon_prefix(qual) {
            owner.rooted = true;
        }
        Some(owner)
    }

    /// unwraps `template_declaration` and function/declaration wrappers to the declarator node.
    fn outer_declarator<'a>(node: Node<'a>) -> Option<Node<'a>> {
        match node.kind() {
            "template_declaration" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() != "template_parameter_list"
                        && let Some(decl) = Self::outer_declarator(child)
                    {
                        return Some(decl);
                    }
                }
                None
            }
            "function_definition" | "declaration" => node.child_by_field_name("declarator"),
            _ => None,
        }
    }

    /// locates the `qualified_identifier` inside a declarator chain.
    fn find_qual<'a>(decl: Node<'a>) -> Option<Node<'a>> {
        match decl.kind() {
            "qualified_identifier" => Some(decl),
            "function_declarator"
            | "pointer_declarator"
            | "array_declarator"
            | "init_declarator" => decl
                .child_by_field_name("declarator")
                .and_then(Self::find_qual),
            "reference_declarator" | "parenthesized_declarator" => {
                let mut cursor = decl.walk();
                for child in decl.named_children(&mut cursor) {
                    if let Some(qual) = Self::find_qual(child) {
                        return Some(qual);
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// extracts the immediate `name` child of a `qualified_identifier`.
    fn first_leaf<'a>(qual: Node<'a>) -> Option<Node<'a>> {
        let mut cursor = qual.walk();
        let mut last = None;
        for child in qual.children_by_field_name("name", &mut cursor) {
            if child.is_named() {
                last = Some(child);
            }
        }
        last
    }

    /// returns whether `qual` has a leading `::` without an outer `scope` field.
    fn colon_prefix(qual: Node) -> bool {
        if qual.child_by_field_name("scope").is_some() {
            return false;
        }
        let mut cursor = qual.walk();
        qual.children(&mut cursor)
            .any(|child| !child.is_named() && child.kind() == "::")
    }

    /// extracts the full owning type path when an out-of-line method has nested qualifiers
    /// such as `geom::Point::print_debug`.
    fn nested_owner(qual: Node, source: &[u8]) -> Option<ScopedRef> {
        let full = ScopeWalker::parse_scoped(qual, source)?;
        if full.path.is_empty() {
            return None;
        }
        let mut path = full.path;
        let name = path.pop()?;
        Some(ScopedRef::new(path, name, full.rooted))
    }

    /// extracts base-class `ScopedRef` targets from a `struct_specifier` or `class_specifier`.
    pub(super) fn extract_bases(node: Node, source: &[u8]) -> Vec<ScopedRef> {
        let record = match Self::unwrap_record(node) {
            Some(record) => record,
            None => return Vec::new(),
        };
        let mut bases = Vec::new();
        let mut cursor = record.walk();
        for child in record.named_children(&mut cursor) {
            if child.kind() != "base_class_clause" {
                continue;
            }
            let mut base_cursor = child.walk();
            for item in child.named_children(&mut base_cursor) {
                if matches!(
                    item.kind(),
                    "type_identifier" | "template_type" | "qualified_identifier"
                ) && let Some(scoped) = ScopeWalker::parse_scoped(item, source)
                {
                    bases.push(scoped);
                }
            }
        }
        bases
    }

    /// extracts ordered `MemberSpan` items from a `struct_specifier` or `class_specifier`
    /// (including when wrapped in a `template_declaration`).
    pub(super) fn extract_members(node: Node, source: &[u8]) -> Vec<MemberSpan> {
        let record = match Self::unwrap_record(node) {
            Some(record) => record,
            None => return Vec::new(),
        };
        let class_name = record
            .child_by_field_name("name")
            .and_then(|name_node| ScopeWalker::parse_scoped(name_node, source))
            .map(|scoped| scoped.name);
        let body = match record.child_by_field_name("body") {
            Some(body) => body,
            None => return Vec::new(),
        };

        let mut members = Vec::new();
        let mut cursor = body.walk();
        for child in body.named_children(&mut cursor) {
            if matches!(child.kind(), "comment" | "access_specifier") {
                continue;
            }
            let end = Self::trailing_semi(child);
            let span = Self::build_member(child, end, class_name.as_deref(), source);
            members.push(span);
        }
        members
    }

    /// unwraps a `template_declaration` to its inner `struct_specifier` or `class_specifier`.
    fn unwrap_record<'a>(node: Node<'a>) -> Option<Node<'a>> {
        match node.kind() {
            "struct_specifier" | "class_specifier" => Some(node),
            "template_declaration" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() != "template_parameter_list"
                        && let Some(record) = Self::unwrap_record(child)
                    {
                        return Some(record);
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// advances `end_byte` past any immediately following `;` sibling tokens.
    fn trailing_semi(node: Node) -> usize {
        let mut end = node.end_byte();
        let mut next = node.next_sibling();
        while let Some(sibling) = next {
            if !sibling.is_named() && sibling.kind() == ";" {
                end = sibling.end_byte();
                next = sibling.next_sibling();
            } else {
                break;
            }
        }
        end
    }

    /// builds a `MemberSpan` from one member declaration inside `field_declaration_list`.
    fn build_member(node: Node, end: usize, class_name: Option<&str>, source: &[u8]) -> MemberSpan {
        let start = node.start_byte();
        let kind = node.kind();

        if matches!(
            kind,
            "friend_declaration" | "static_assert_declaration" | "using_declaration"
        ) || kind.starts_with("preproc_")
        {
            return MemberSpan {
                start,
                end,
                name: Self::member_name(node, source),
                is_method: false,
                is_data: true,
                is_virtual: false,
                is_special: true,
                is_protocol: false,
                is_operator: false,
                op_token: None,
                refs: ScopeWalker::collect_signature(node, source),
                body_refs: ScopeWalker::collect_body(node, source),
            };
        }

        if Self::is_nestedtype(node) {
            let name = Self::nested_typename(node, source);
            let unnamed = name.is_none();
            let refs = ScopeWalker::collect_body(node, source);
            return MemberSpan {
                start,
                end,
                name,
                is_method: false,
                is_data: true,
                is_virtual: false,
                is_special: unnamed,
                is_protocol: false,
                is_operator: false,
                op_token: None,
                refs: refs.clone(),
                body_refs: refs,
            };
        }

        let is_method = Self::member_ismethod(node);
        let is_operator = Self::has_operator(node);
        let op_token = if is_operator {
            Self::operator_token(node, source)
        } else {
            None
        };
        let is_cast = Self::has_opcast(node);
        let name = Self::member_name(node, source);
        let is_ctor = is_method && class_name.is_some() && name.as_deref() == class_name;
        let is_dtor = name
            .as_deref()
            .is_some_and(|member| member.starts_with('~'));
        let is_assign = op_token.as_deref() == Some("=");
        let is_virtual = is_method && Self::member_isvirtual(node, source);
        let is_protocol = is_method
            && name
                .as_deref()
                .is_some_and(|member| PROTOCOL_METHODS.contains(&member));
        let is_special = !is_method || is_ctor || is_dtor || is_cast || is_assign;

        let refs = if is_method {
            ScopeWalker::collect_signature(node, source)
        } else {
            ScopeWalker::collect_body(node, source)
        };
        let body_refs = ScopeWalker::collect_body(node, source);

        MemberSpan {
            start,
            end,
            name,
            is_method,
            is_data: !is_method,
            is_virtual,
            is_special,
            is_protocol,
            is_operator,
            op_token,
            refs,
            body_refs,
        }
    }

    /// checks whether a class member item is a nested type definition (`struct`, `class`,
    /// `enum`, `union`, `using`, or `typedef`).
    fn is_nestedtype(node: Node) -> bool {
        match node.kind() {
            "alias_declaration" | "type_definition" => true,
            "template_declaration" => {
                let mut cursor = node.walk();
                node.named_children(&mut cursor)
                    .filter(|child| child.kind() != "template_parameter_list")
                    .any(Self::is_nestedtype)
            }
            "field_declaration" => {
                let has_decl = node.child_by_field_name("declarator").is_some();
                if has_decl {
                    return false;
                }
                node.child_by_field_name("type").is_some_and(|type_node| {
                    matches!(
                        type_node.kind(),
                        "struct_specifier"
                            | "class_specifier"
                            | "enum_specifier"
                            | "union_specifier"
                    )
                })
            }
            _ => false,
        }
    }

    /// extracts the declared name of a nested type member when present.
    fn nested_typename(node: Node, source: &[u8]) -> Option<String> {
        Self::declared_symbols(node, source).into_iter().next()
    }

    /// returns whether a class member node declares or defines a member function.
    fn member_ismethod(node: Node) -> bool {
        match node.kind() {
            "function_definition" => true,
            "template_declaration" => {
                let mut cursor = node.walk();
                node.named_children(&mut cursor)
                    .filter(|child| child.kind() != "template_parameter_list")
                    .any(Self::member_ismethod)
            }
            "field_declaration" | "declaration" => {
                let mut cursor = node.walk();
                node.children_by_field_name("declarator", &mut cursor)
                    .any(|decl| ScopeWalker::has_funcdecl(decl) || decl.kind() == "operator_cast")
            }
            _ => false,
        }
    }

    /// checks whether a member node contains a C++ conversion operator (`operator_cast`).
    fn has_opcast(node: Node) -> bool {
        match node.kind() {
            "operator_cast" => true,
            "template_declaration" => {
                let mut cursor = node.walk();
                node.named_children(&mut cursor)
                    .filter(|child| child.kind() != "template_parameter_list")
                    .any(Self::has_opcast)
            }
            "function_definition" | "declaration" | "field_declaration" => {
                let mut cursor = node.walk();
                node.children_by_field_name("declarator", &mut cursor)
                    .any(Self::has_opcast)
            }
            _ => false,
        }
    }

    /// checks whether a member method has `virtual`, `override`, `final`, or `= 0`.
    fn member_isvirtual(node: Node, source: &[u8]) -> bool {
        match node.kind() {
            "virtual" | "virtual_specifier" | "pure_virtual_clause" => true,
            "storage_class_specifier" => {
                node.utf8_text(source).ok().map(str::trim) == Some("virtual")
            }
            "compound_statement" | "try_statement" | "field_initializer_list" => false,
            _ => {
                let mut cursor = node.walk();
                node.children(&mut cursor)
                    .any(|child| Self::member_isvirtual(child, source))
            }
        }
    }

    /// extracts the primary identifier or operator name of a class member.
    fn member_name(node: Node, source: &[u8]) -> Option<String> {
        match node.kind() {
            "template_declaration" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() != "template_parameter_list"
                        && let Some(name) = Self::member_name(child, source)
                    {
                        return Some(name);
                    }
                }
                None
            }
            "function_definition" | "declaration" | "field_declaration" => {
                let mut cursor = node.walk();
                for decl in node.children_by_field_name("declarator", &mut cursor) {
                    if let Some(name) = Self::extract_core(decl, source) {
                        return Some(name);
                    }
                }
                None
            }
            _ => Self::declared_symbols(node, source).into_iter().next(),
        }
    }

    /// classifies a non-macro AST node into its semantic `BlockKind`.
    pub(super) fn classify_block(node: Node, source: &[u8]) -> BlockKind {
        let kind = node.kind();
        if kind == "using_declaration"
            && let Some(using_kind) = Self::parse_using(node, source)
        {
            return match using_kind {
                UsingKind::Declaration { alias, target } => BlockKind::UsingDecl { alias, target },
                UsingKind::Directive { namespace } => BlockKind::UsingDir { namespace },
            };
        }

        if kind == "namespace_alias_definition"
            && let Some((alias, target)) = Self::namespace_alias(node, source)
        {
            return BlockKind::NamespaceAlias { alias, target };
        }

        if let Some(concept_name) = Self::concept_name(node, source) {
            return BlockKind::Concept { name: concept_name };
        }

        if let Some((primary, arg_types)) = Self::parse_spec(node, source) {
            return BlockKind::Specialization { primary, arg_types };
        }

        if Self::has_operator(node) {
            return BlockKind::Operator {
                token: Self::operator_token(node, source),
                sig_refs: Box::new(ScopeWalker::collect_signature(node, source)),
                body_refs: Box::new(ScopeWalker::collect_body(node, source)),
            };
        }

        if kind.starts_with("preproc_") {
            return BlockKind::Directive;
        }

        BlockKind::Regular
    }

    /// extracts the declared name when `node` is a `concept_definition` or templated concept.
    fn concept_name(node: Node, source: &[u8]) -> Option<String> {
        match node.kind() {
            "concept_definition" => node
                .child_by_field_name("name")
                .and_then(|name| name.utf8_text(source).ok())
                .map(|text| text.trim().to_string()),
            "template_declaration" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() != "template_parameter_list"
                        && let Some(name) = Self::concept_name(child, source)
                    {
                        return Some(name);
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// detects an explicit or partial template specialization and returns `(primary, arg_types)`.
    fn parse_spec(node: Node, source: &[u8]) -> Option<(ScopedRef, Vec<ScopedRef>)> {
        if node.kind() != "template_declaration" {
            return None;
        }

        let mut param_names = HashSet::new();
        let mut inner_node = None;
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if child.kind() == "template_parameter_list" {
                Self::collect_tparamnames(child, source, &mut param_names);
            } else {
                inner_node = Some(child);
            }
        }

        let inner = inner_node?;
        let spec_node = Self::find_specname(inner)?;
        let primary = ScopeWalker::parse_scoped(spec_node, source)?;
        let mut arg_types = Vec::new();
        if let Some(args) = Self::find_targlist(spec_node) {
            let refs = ScopeWalker::collect_body(args, source);
            for type_ref in refs.type_refs {
                let shadowed = type_ref.path.is_empty()
                    && !type_ref.rooted
                    && param_names.contains(&type_ref.name);
                if !shadowed {
                    arg_types.push(type_ref);
                }
            }
            for val_ref in refs.value_refs {
                let shadowed = val_ref.target.path.is_empty()
                    && !val_ref.target.rooted
                    && param_names.contains(&val_ref.target.name);
                if !shadowed {
                    arg_types.push(val_ref.target);
                }
            }
        }
        Some((primary, arg_types))
    }

    /// collects template parameter identifiers declared on a partial specialization.
    fn collect_tparamnames(list: Node, source: &[u8], out: &mut HashSet<String>) {
        let mut cursor = list.walk();
        for child in list.named_children(&mut cursor) {
            match child.kind() {
                "type_parameter_declaration"
                | "variadic_type_parameter_declaration"
                | "template_template_parameter_declaration" => {
                    let mut inner = child.walk();
                    for item in child.named_children(&mut inner) {
                        if item.kind() == "type_identifier"
                            && let Ok(text) = item.utf8_text(source)
                        {
                            out.insert(text.to_string());
                        }
                    }
                }
                "optional_type_parameter_declaration" => {
                    if let Some(name) = child.child_by_field_name("name")
                        && let Ok(text) = name.utf8_text(source)
                    {
                        out.insert(text.to_string());
                    }
                }
                "parameter_declaration"
                | "optional_parameter_declaration"
                | "variadic_parameter_declaration" => {
                    if let Some(decl) = child.child_by_field_name("declarator")
                        && let Some(ident) = Self::extract_core(decl, source)
                    {
                        out.insert(ident);
                    }
                }
                _ => {}
            }
        }
    }

    /// locates a `template_type` or `template_function` specialization name on an inner
    /// template declaration.
    fn find_specname<'a>(node: Node<'a>) -> Option<Node<'a>> {
        match node.kind() {
            "struct_specifier" | "class_specifier" => {
                let name = node.child_by_field_name("name")?;
                if Self::ends_template(name) {
                    Some(name)
                } else {
                    None
                }
            }
            "function_definition" | "declaration" => {
                let mut cursor = node.walk();
                for decl in node.children_by_field_name("declarator", &mut cursor) {
                    if let Some(found) = Self::find_declspec(decl) {
                        return Some(found);
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// unwraps a declarator to find a trailing `template_function` specialization.
    fn find_declspec<'a>(decl: Node<'a>) -> Option<Node<'a>> {
        match decl.kind() {
            "template_function" => Some(decl),
            "qualified_identifier" => {
                if Self::ends_template(decl) {
                    Some(decl)
                } else {
                    None
                }
            }
            "function_declarator"
            | "pointer_declarator"
            | "array_declarator"
            | "init_declarator" => decl
                .child_by_field_name("declarator")
                .and_then(Self::find_declspec),
            "reference_declarator" | "parenthesized_declarator" => {
                let mut cursor = decl.walk();
                for child in decl.named_children(&mut cursor) {
                    if let Some(found) = Self::find_declspec(child) {
                        return Some(found);
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// returns whether `node` is a `template_type`/`template_function` or a
    /// `qualified_identifier` whose leaf is one.
    fn ends_template(node: Node) -> bool {
        match node.kind() {
            "template_type" | "template_function" => true,
            "qualified_identifier" => {
                let mut cursor = node.walk();
                let mut last = None;
                for child in node.children_by_field_name("name", &mut cursor) {
                    if child.is_named() {
                        last = Some(child);
                    }
                }
                last.is_some_and(Self::ends_template)
            }
            _ => false,
        }
    }

    /// extracts the `template_argument_list` from a specialization name node.
    fn find_targlist<'a>(node: Node<'a>) -> Option<Node<'a>> {
        match node.kind() {
            "template_type" | "template_function" => node.child_by_field_name("arguments"),
            "qualified_identifier" => {
                let mut cursor = node.walk();
                let mut last = None;
                for child in node.children_by_field_name("name", &mut cursor) {
                    if child.is_named() {
                        last = Some(child);
                    }
                }
                last.and_then(Self::find_targlist)
            }
            _ => None,
        }
    }

    /// extracts identifier tokens referenced in `#if`, `#ifdef`, `#ifndef`, and `#elif`
    /// conditional expressions.
    pub(super) fn cond_refs(node: Node, source: &[u8]) -> HashSet<String> {
        let mut refs = HashSet::new();
        Self::collect_cond(node, source, &mut refs);
        refs
    }

    /// recursively collects identifier tokens from preprocessor conditional headers and
    /// `#elif` / `#elifdef` alternatives.
    fn collect_cond(node: Node, source: &[u8], refs: &mut HashSet<String>) {
        match node.kind() {
            "preproc_ifdef" => {
                if let Some(name_node) = node.child_by_field_name("name")
                    && let Ok(text) = name_node.utf8_text(source)
                {
                    refs.insert(text.to_string());
                }
                if let Some(alt) = node.child_by_field_name("alternative") {
                    Self::collect_cond(alt, source, refs);
                }
            }
            "preproc_if" | "preproc_elif" => {
                if let Some(cond) = node.child_by_field_name("condition") {
                    Self::collect_condexpr(cond, source, refs);
                }
                if let Some(alt) = node.child_by_field_name("alternative") {
                    Self::collect_cond(alt, source, refs);
                }
            }
            "preproc_elifdef" => {
                if let Some(name_node) = node.child_by_field_name("name")
                    && let Ok(text) = name_node.utf8_text(source)
                {
                    refs.insert(text.to_string());
                }
                if let Some(alt) = node.child_by_field_name("alternative") {
                    Self::collect_cond(alt, source, refs);
                }
            }
            _ => {}
        }
    }

    /// walks a preprocessor conditional expression AST node and extracts identifier tokens.
    fn collect_condexpr(node: Node, source: &[u8], refs: &mut HashSet<String>) {
        if node.kind() == "identifier" {
            if let Ok(text) = node.utf8_text(source) {
                refs.insert(text.to_string());
            }
            return;
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            Self::collect_condexpr(child, source, refs);
        }
    }
}
