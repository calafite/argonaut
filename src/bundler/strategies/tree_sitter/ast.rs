// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19

//! tree-sitter ast and symbol analysis helpers.

use super::*;

impl BundleUtilities {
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

    /// extracts all symbol names declared or defined by node.
    pub(super) fn declared_symbols(node: Node, source: &[u8]) -> Vec<String> {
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

    /// recursively unwraps C++ declarators and qualified names to extract the core symbol name.
    pub(super) fn extract_core(node: Node, source: &[u8]) -> Option<String> {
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

    /// collects all identifier, type, namespace, operator, and macro-argument references under
    /// node.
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
    /// rather than an explicit call or expression reference.
    pub(super) fn declared_op(node: Node) -> bool {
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

    /// scans raw preprocessor text text for identifier words and inserts them into refs.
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
}
