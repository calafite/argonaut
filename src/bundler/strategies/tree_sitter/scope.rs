// author: Walter Linhares
// created: 2026-12-20
// modified: 2026-12-20

//! lexical scope tracking and four-channel reference classification over Tree-sitter C++ ASTs.

use super::BundleUtilities;
use std::collections::HashSet;
use tree_sitter::Node;

/// qualified or unqualified C++ symbol reference.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ScopedRef {
    /// namespace or enclosing type path segments preceding the leaf name.
    pub path: Vec<String>,

    /// leaf identifier, type name, or operator name.
    pub name: String,

    /// whether the reference begins with a leading global `::` qualifier.
    pub rooted: bool,
}

impl ScopedRef {
    /// constructs a scoped reference from explicit path segments, leaf name, and root flag.
    pub(super) fn new(path: Vec<String>, name: impl Into<String>, rooted: bool) -> Self {
        Self {
            path,
            name: name.into(),
            rooted,
        }
    }

    /// constructs an unqualified reference without leading `::`.
    pub(super) fn unqualified(name: impl Into<String>) -> Self {
        Self {
            path: Vec::new(),
            name: name.into(),
            rooted: false,
        }
    }
}

/// value, function, or indirect callable reference with optional syntactic call arity.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ValueRef {
    /// qualified or unqualified target symbol.
    pub target: ScopedRef,

    /// syntactic argument count for direct call sites, or `None` for indirect references.
    pub arity: Option<usize>,
}

/// four-channel references extracted from a C++ declaration, signature, or body.
#[derive(Debug, Clone, Default)]
pub(crate) struct BlockRefs {
    /// type names referenced in type positions, template arguments, bases, and constraints.
    pub type_refs: HashSet<ScopedRef>,

    /// value, variable, and function references with optional call arity.
    pub value_refs: Vec<ValueRef>,

    /// member field and method names accessed via `.`, `->`, `.*`, or `->*`.
    pub member_refs: HashSet<String>,

    /// operator tokens observed in expressions, calls, subscripts, and pointer dereferences.
    pub operator_tokens: HashSet<String>,
}

impl BlockRefs {
    /// merges all four reference channels from `other` into `self`.
    pub(super) fn extend(&mut self, other: Self) {
        self.type_refs.extend(other.type_refs);
        self.value_refs.extend(other.value_refs);
        self.member_refs.extend(other.member_refs);
        self.operator_tokens.extend(other.operator_tokens);
    }
}

/// active lexical scope bindings inside a statement, parameter list, template, or class.
#[derive(Debug, Default)]
struct ScopeFrame {
    /// local variables, parameters, loop vars, catch vars, captures, and class fields.
    locals: HashSet<String>,

    /// local variables and parameters known to have primitive built-in types.
    prim_locals: HashSet<String>,

    /// template type parameter identifiers declared in this scope.
    type_params: HashSet<String>,

    /// member method identifiers declared on an enclosing class or struct.
    class_methods: HashSet<String>,
}

/// lexical scope-stack AST walker emitting four-channel `BlockRefs`.
pub(super) struct ScopeWalker<'a> {
    /// UTF-8 source buffer matching the walked Tree-sitter syntax tree.
    source: &'a [u8],

    /// active lexical scope stack ordered from outermost to innermost frame.
    frames: Vec<ScopeFrame>,

    /// accumulated references across type, value, member, and operator channels.
    refs: BlockRefs,
}

impl ScopeWalker<'_> {
    /// collects references from a declaration or operator signature while skipping function bodies
    /// and constructor member initializer lists.
    pub(super) fn collect_signature(node: Node, source: &[u8]) -> BlockRefs {
        let mut walker = ScopeWalker {
            source,
            frames: Vec::new(),
            refs: BlockRefs::default(),
        };
        walker.walk_signature(node);
        walker.refs
    }

    /// collects full four-channel references across `node` including signature and body.
    pub(super) fn collect_body(node: Node, source: &[u8]) -> BlockRefs {
        let mut walker = ScopeWalker {
            source,
            frames: Vec::new(),
            refs: BlockRefs::default(),
        };
        walker.walk_node(node);
        walker.refs
    }
}

impl<'a> ScopeWalker<'a> {
    /// parses an identifier, template specialization, or qualified identifier into a `ScopedRef`.
    pub(super) fn parse_scoped(node: Node, source: &[u8]) -> Option<ScopedRef> {
        match node.kind() {
            "identifier"
            | "type_identifier"
            | "field_identifier"
            | "namespace_identifier"
            | "operator_name"
            | "destructor_name" => node
                .utf8_text(source)
                .ok()
                .map(|text| ScopedRef::unqualified(text.trim())),
            "template_type" | "template_function" | "template_method" => node
                .child_by_field_name("name")
                .and_then(|name| Self::parse_scoped(name, source)),
            "dependent_name" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if let Some(scoped) = Self::parse_scoped(child, source) {
                        return Some(scoped);
                    }
                }
                None
            }
            "qualified_identifier" => {
                let name_node = Self::qualified_leaf(node)?;
                let mut inner = Self::parse_scoped(name_node, source)?;
                match node.child_by_field_name("scope") {
                    Some(scope_node) => {
                        let segment = Self::scope_segment(scope_node, source)?;
                        inner.path.insert(0, segment);
                    }
                    None => {
                        if Self::has_colon(node) {
                            inner.rooted = true;
                        }
                    }
                }
                Some(inner)
            }
            _ => None,
        }
    }

    /// converts an `operator<op>` token string into its bare operator symbol.
    pub(super) fn op_symbol(raw_name: &str) -> String {
        let trimmed = raw_name.trim();
        let rest = trimmed.strip_prefix("operator").unwrap_or(trimmed);
        rest.trim().to_string()
    }

    /// extracts the rightmost named `name` child from a `qualified_identifier`.
    fn qualified_leaf<'b>(node: Node<'b>) -> Option<Node<'b>> {
        let mut cursor = node.walk();
        let mut last = None;
        for child in node.children_by_field_name("name", &mut cursor) {
            if child.is_named() {
                last = Some(child);
            }
        }
        last
    }

    /// returns whether `node` has a direct `::` token child.
    fn has_colon(node: Node) -> bool {
        let mut cursor = node.walk();
        node.children(&mut cursor)
            .any(|child| !child.is_named() && child.kind() == "::")
    }

    /// extracts a single path segment name from a qualifier `scope` node.
    fn scope_segment(scope_node: Node, source: &[u8]) -> Option<String> {
        match scope_node.kind() {
            "namespace_identifier" | "identifier" | "type_identifier" => scope_node
                .utf8_text(source)
                .ok()
                .map(|text| text.trim().to_string()),
            "template_type" | "dependent_name" => {
                Self::parse_scoped(scope_node, source).map(|scoped| scoped.name)
            }
            _ => None,
        }
    }

    /// returns UTF-8 text for `node` when valid.
    fn node_text(&self, node: Node) -> Option<&'a str> {
        node.utf8_text(self.source).ok()
    }

    /// pushes a fresh lexical scope frame onto the stack.
    fn push_frame(&mut self) {
        self.frames.push(ScopeFrame::default());
    }

    /// pops the active lexical scope frame from the stack.
    fn pop_frame(&mut self) {
        self.frames.pop();
    }

    /// inserts a local value binding into the innermost active frame.
    fn add_local(&mut self, name: &str) {
        if let Some(frame) = self.frames.last_mut() {
            frame.locals.insert(name.to_string());
        }
    }

    /// inserts a primitive-typed local binding into the innermost active frame.
    fn add_prim(&mut self, name: &str) {
        if let Some(frame) = self.frames.last_mut() {
            frame.locals.insert(name.to_string());
            frame.prim_locals.insert(name.to_string());
        }
    }

    /// returns whether `node` is a built-in primitive or sized scalar type specifier.
    fn is_primtype(node: Node) -> bool {
        matches!(node.kind(), "primitive_type" | "sized_type_specifier")
    }

    /// checks whether `expr` is guaranteed to involve only primitive/literal operands so built-in
    /// scalar arithmetic does not trigger overloaded operator tokens.
    fn is_primexpr(&self, expr: Node) -> bool {
        match expr.kind() {
            "number_literal" | "char_literal" | "string_literal" | "raw_string_literal"
            | "true" | "false" | "null" => true,
            "identifier" => {
                let text = match self.node_text(expr) {
                    Some(text) => text,
                    None => return false,
                };
                for frame in self.frames.iter().rev() {
                    if frame.locals.contains(text) {
                        return frame.prim_locals.contains(text);
                    }
                }
                false
            }
            "parenthesized_expression" => {
                let mut cursor = expr.walk();
                let mut has_inner = false;
                for child in expr.named_children(&mut cursor) {
                    has_inner = true;
                    if !self.is_primexpr(child) {
                        return false;
                    }
                }
                has_inner
            }
            "binary_expression" => {
                let left = expr.child_by_field_name("left");
                let right = expr.child_by_field_name("right");
                match (left, right) {
                    (Some(left_node), Some(right_node)) => {
                        self.is_primexpr(left_node) && self.is_primexpr(right_node)
                    }
                    _ => false,
                }
            }
            "unary_expression" | "update_expression" => expr
                .child_by_field_name("argument")
                .is_some_and(|arg| self.is_primexpr(arg)),
            _ => false,
        }
    }

    /// inserts a template type parameter name into the innermost active frame.
    fn add_typeparam(&mut self, name: &str) {
        if let Some(frame) = self.frames.last_mut() {
            frame.type_params.insert(name.to_string());
        }
    }

    /// checks whether `name` is shadowed by a local value binding in any active frame.
    fn is_local(&self, name: &str) -> bool {
        self.frames
            .iter()
            .rev()
            .any(|frame| frame.locals.contains(name))
    }

    /// checks whether `name` matches an active template type parameter.
    fn is_typeparam(&self, name: &str) -> bool {
        self.frames
            .iter()
            .rev()
            .any(|frame| frame.type_params.contains(name))
    }

    /// checks whether `name` matches a member method of an enclosing class frame.
    fn is_classmethod(&self, name: &str) -> bool {
        self.frames
            .iter()
            .rev()
            .any(|frame| frame.class_methods.contains(name))
    }

    /// records a type reference unless it is an unqualified template type parameter.
    fn record_type(&mut self, target: ScopedRef) {
        if target.path.is_empty() && !target.rooted && self.is_typeparam(&target.name) {
            return;
        }
        self.refs.type_refs.insert(target);
    }

    /// records a value or callable reference, suppressing unqualified shadowed locals and
    /// routing enclosing-class unqualified method references to `member_refs`.
    fn record_value(&mut self, target: ScopedRef, arity: Option<usize>) {
        if target.path.is_empty() && !target.rooted {
            if self.is_local(&target.name) {
                return;
            }
            if self.is_classmethod(&target.name) {
                self.refs.member_refs.insert(target.name);
                return;
            }
        }
        self.refs.value_refs.push(ValueRef { target, arity });
    }

    /// walks only the signature portion of a declaration, template, or function definition.
    fn walk_signature(&mut self, node: Node) {
        match node.kind() {
            "template_declaration" => {
                self.push_frame();
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    match child.kind() {
                        "template_parameter_list" => self.walk_tparams(child),
                        "requires_clause" => self.walk_requires(child),
                        "template" | "comment" => {}
                        _ => self.walk_signature(child),
                    }
                }
                self.pop_frame();
            }
            "friend_declaration" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() != "comment" {
                        self.walk_signature(child);
                    }
                }
            }
            "function_definition" | "declaration" => {
                self.push_frame();
                if let Some(type_node) = node.child_by_field_name("type") {
                    self.walk_type(type_node);
                }
                let mut cursor = node.walk();
                for decl in node.children_by_field_name("declarator", &mut cursor) {
                    self.walk_sigdecl(decl);
                }
                let mut child_cursor = node.walk();
                for child in node.named_children(&mut child_cursor) {
                    if matches!(child.kind(), "requires_clause" | "noexcept") {
                        self.walk_node(child);
                    }
                }
                self.pop_frame();
            }
            _ => self.walk_type(node),
        }
    }

    /// walks a declarator in signature-only mode, recording parameter types, constraints, and
    /// enclosing qualifier types while skipping the declared operator/function leaf name.
    fn walk_sigdecl(&mut self, node: Node) {
        match node.kind() {
            "function_declarator" | "abstract_function_declarator" => {
                if let Some(inner) = node.child_by_field_name("declarator") {
                    self.walk_sigdecl(inner);
                }
                if let Some(params) = node.child_by_field_name("parameters") {
                    self.walk_params(params);
                }
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    match child.kind() {
                        "trailing_return_type" => self.walk_type(child),
                        "requires_clause" => self.walk_requires(child),
                        "noexcept" => self.walk_node(child),
                        _ => {}
                    }
                }
            }
            "pointer_declarator" | "array_declarator" | "init_declarator" => {
                if let Some(inner) = node.child_by_field_name("declarator") {
                    self.walk_sigdecl(inner);
                }
            }
            "reference_declarator" | "parenthesized_declarator" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.walk_sigdecl(child);
                }
            }
            "operator_cast" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() != "comment" {
                        self.walk_type(child);
                    }
                }
            }
            "qualified_identifier" => {
                self.walk_qualscope(node);
                if let Some(leaf) = Self::qualified_leaf(node) {
                    self.walk_sigdecl(leaf);
                }
            }
            "template_function" | "template_method" => {
                if let Some(args) = node.child_by_field_name("arguments") {
                    self.walk_targlist(args);
                }
            }
            _ => {}
        }
    }

    /// walks any `template_type` or `decltype` components inside the `scope` of a
    /// `qualified_identifier` without treating the scope path itself as an unqualified leaf.
    fn walk_qualscope(&mut self, node: Node) {
        if let Some(scope_node) = node.child_by_field_name("scope") {
            match scope_node.kind() {
                "template_type" => {
                    if let Some(args) = scope_node.child_by_field_name("arguments") {
                        self.walk_targlist(args);
                    }
                }
                "decltype" => self.walk_node(scope_node),
                "dependent_name" => self.walk_type(scope_node),
                _ => {}
            }
        }
        if let Some(leaf) = Self::qualified_leaf(node)
            && leaf.kind() == "qualified_identifier"
        {
            self.walk_qualscope(leaf);
        }
    }

    /// walks any template argument lists inside a `qualified_identifier` chain.
    fn walk_qualtemplate(&mut self, node: Node) {
        if let Some(scope_node) = node.child_by_field_name("scope") {
            match scope_node.kind() {
                "template_type" => {
                    if let Some(args) = scope_node.child_by_field_name("arguments") {
                        self.walk_targlist(args);
                    }
                }
                "decltype" => self.walk_node(scope_node),
                _ => {}
            }
        }
        if let Some(leaf) = Self::qualified_leaf(node) {
            match leaf.kind() {
                "qualified_identifier" => self.walk_qualtemplate(leaf),
                "template_function" | "template_method" | "template_type" => {
                    if let Some(args) = leaf.child_by_field_name("arguments") {
                        self.walk_targlist(args);
                    }
                }
                "dependent_name" => {
                    let mut cursor = leaf.walk();
                    for child in leaf.named_children(&mut cursor) {
                        if let Some(args) = child.child_by_field_name("arguments") {
                            self.walk_targlist(args);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// walks any node in statement or expression context.
    fn walk_node(&mut self, node: Node) {
        match node.kind() {
            "comment" => {}
            "preproc_arg" => {
                if let Some(text) = self.node_text(node) {
                    let mut idents = HashSet::new();
                    BundleUtilities::extract_idents(text, &mut idents);
                    for ident in idents {
                        self.refs.value_refs.push(ValueRef {
                            target: ScopedRef::unqualified(ident),
                            arity: None,
                        });
                    }
                }
            }
            "preproc_defined" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() == "identifier"
                        && let Some(text) = self.node_text(child)
                    {
                        self.refs.value_refs.push(ValueRef {
                            target: ScopedRef::unqualified(text),
                            arity: None,
                        });
                    }
                }
            }
            "operator_name" => {
                if !BundleUtilities::declared_op(node)
                    && let Some(text) = self.node_text(node)
                {
                    self.refs.operator_tokens.insert(Self::op_symbol(text));
                    self.record_value(ScopedRef::unqualified(text.trim()), None);
                }
            }
            "compound_statement" => {
                self.push_frame();
                self.walk_children(node);
                self.pop_frame();
            }
            "for_statement" => {
                self.push_frame();
                self.walk_children(node);
                self.pop_frame();
            }
            "for_range_loop" => self.walk_forrange(node),
            "if_statement" | "while_statement" | "switch_statement" => {
                self.push_frame();
                self.walk_children(node);
                self.pop_frame();
            }
            "catch_clause" => {
                self.push_frame();
                if let Some(params) = node.child_by_field_name("parameters") {
                    self.walk_params(params);
                }
                if let Some(body) = node.child_by_field_name("body") {
                    self.walk_node(body);
                }
                self.pop_frame();
            }
            "lambda_expression" => self.walk_lambda(node),
            "template_declaration" => self.walk_template(node),
            "function_definition" => self.walk_funcdef(node),
            "class_specifier" | "struct_specifier" => self.walk_record(node),
            "declaration" => self.walk_decl(node),
            "field_declaration" => self.walk_field(node),
            "alias_declaration" | "type_definition" => self.walk_typealias(node),
            "using_declaration" => self.walk_using(node),
            "requires_clause" | "requires_expression" => self.walk_requires(node),
            "condition_clause" => {
                if let Some(init) = node.child_by_field_name("initializer") {
                    self.walk_node(init);
                }
                if let Some(val) = node.child_by_field_name("value") {
                    self.walk_node(val);
                }
            }
            "field_expression" => self.walk_fieldexpr(node),
            "call_expression" => self.walk_call(node),
            "subscript_expression" => {
                self.refs.operator_tokens.insert("[]".to_string());
                self.walk_children(node);
            }
            "binary_expression" => self.walk_binary(node),
            "unary_expression" => {
                if !self.is_primexpr(node)
                    && let Some(op_node) = node.child_by_field_name("operator")
                    && let Some(op_text) = self.node_text(op_node)
                {
                    self.refs.operator_tokens.insert(op_text.to_string());
                }
                if let Some(arg) = node.child_by_field_name("argument") {
                    self.walk_node(arg);
                }
            }
            "pointer_expression" => {
                if let Some(op_node) = node.child_by_field_name("operator")
                    && self.node_text(op_node) == Some("*")
                {
                    self.refs.operator_tokens.insert("*".to_string());
                }
                if let Some(arg) = node.child_by_field_name("argument") {
                    self.walk_node(arg);
                }
            }
            "update_expression" => {
                if !self.is_primexpr(node)
                    && let Some(op_node) = node.child_by_field_name("operator")
                    && let Some(op_text) = self.node_text(op_node)
                {
                    self.refs.operator_tokens.insert(op_text.to_string());
                }
                if let Some(arg) = node.child_by_field_name("argument") {
                    self.walk_node(arg);
                }
            }
            "assignment_expression" => {
                let left = node.child_by_field_name("left");
                let right = node.child_by_field_name("right");
                let prim_assign = match (left, right) {
                    (Some(left_node), Some(right_node)) => {
                        self.is_primexpr(left_node) && self.is_primexpr(right_node)
                    }
                    _ => false,
                };
                if !prim_assign
                    && let Some(op_node) = node.child_by_field_name("operator")
                    && let Some(op_text) = self.node_text(op_node)
                {
                    self.refs.operator_tokens.insert(op_text.to_string());
                }
                if let Some(left_node) = left {
                    self.walk_node(left_node);
                }
                if let Some(right_node) = right {
                    self.walk_node(right_node);
                }
            }
            "cast_expression" => {
                if let Some(type_node) = node.child_by_field_name("type") {
                    self.walk_type(type_node);
                }
                if let Some(val) = node.child_by_field_name("value") {
                    self.walk_node(val);
                }
            }
            "sizeof_expression" => {
                if let Some(type_node) = node.child_by_field_name("type") {
                    self.walk_type(type_node);
                }
                if let Some(val) = node.child_by_field_name("value") {
                    self.walk_node(val);
                }
            }
            "new_expression" => {
                if let Some(type_node) = node.child_by_field_name("type") {
                    self.walk_type(type_node);
                }
                if let Some(place) = node.child_by_field_name("placement") {
                    self.walk_node(place);
                }
                if let Some(args) = node.child_by_field_name("arguments") {
                    self.walk_node(args);
                }
                if let Some(decl) = node.child_by_field_name("declarator") {
                    self.walk_node(decl);
                }
            }
            "type_descriptor" => self.walk_type(node),
            "template_type" => {
                if let Some(args) = node.child_by_field_name("arguments") {
                    self.walk_targlist(args);
                }
                if let Some(scoped) = Self::parse_scoped(node, self.source) {
                    self.record_type(scoped);
                }
            }
            "template_function" => {
                if let Some(args) = node.child_by_field_name("arguments") {
                    self.walk_targlist(args);
                }
                if let Some(scoped) = Self::parse_scoped(node, self.source) {
                    self.record_value(scoped, None);
                }
            }
            "qualified_identifier" => {
                self.walk_qualtemplate(node);
                if let Some(scoped) = Self::parse_scoped(node, self.source) {
                    if Self::op_leaf(&scoped.name) {
                        self.refs
                            .operator_tokens
                            .insert(Self::op_symbol(&scoped.name));
                    }
                    self.record_value(scoped, None);
                }
            }
            "type_identifier" => {
                if let Some(text) = self.node_text(node) {
                    self.record_type(ScopedRef::unqualified(text));
                }
            }
            "identifier" => {
                if let Some(text) = self.node_text(node) {
                    self.record_value(ScopedRef::unqualified(text), None);
                }
            }
            _ => self.walk_children(node),
        }
    }

    /// returns whether `leaf_name` is an `operator...` spelling.
    fn op_leaf(leaf_name: &str) -> bool {
        leaf_name.starts_with("operator")
    }

    /// walks all named children of `node` in expression/statement context.
    fn walk_children(&mut self, node: Node) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            self.walk_node(child);
        }
    }

    /// walks a node in type context, recording types into `type_refs` without local suppression.
    fn walk_type(&mut self, node: Node) {
        match node.kind() {
            "comment"
            | "primitive_type"
            | "sized_type_specifier"
            | "placeholder_type_specifier" => {}
            "type_identifier" | "namespace_identifier" => {
                if let Some(text) = self.node_text(node) {
                    self.record_type(ScopedRef::unqualified(text));
                }
            }
            "identifier" => {
                if let Some(text) = self.node_text(node) {
                    self.record_type(ScopedRef::unqualified(text));
                }
            }
            "template_type" => {
                if let Some(args) = node.child_by_field_name("arguments") {
                    self.walk_targlist(args);
                }
                if let Some(scoped) = Self::parse_scoped(node, self.source) {
                    self.record_type(scoped);
                }
            }
            "qualified_identifier" => {
                self.walk_qualtemplate(node);
                if let Some(scoped) = Self::parse_scoped(node, self.source) {
                    self.record_type(scoped);
                }
            }
            "decltype" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.walk_node(child);
                }
            }
            _ => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.walk_type(child);
                }
            }
        }
    }

    /// walks a `template_argument_list`, routing type descriptors to `walk_type` and
    /// expressions to `walk_node`.
    fn walk_targlist(&mut self, node: Node) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "type_descriptor" | "type_identifier" | "template_type" => self.walk_type(child),
                _ => self.walk_node(child),
            }
        }
    }

    /// walks a `template_parameter_list`, registering type and non-type template parameters.
    fn walk_tparams(&mut self, node: Node) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "type_parameter_declaration" | "variadic_type_parameter_declaration" => {
                    let mut inner = child.walk();
                    for item in child.named_children(&mut inner) {
                        if item.kind() == "type_identifier"
                            && let Some(text) = self.node_text(item)
                        {
                            self.add_typeparam(text);
                        }
                    }
                }
                "optional_type_parameter_declaration" => {
                    if let Some(name_node) = child.child_by_field_name("name")
                        && let Some(text) = self.node_text(name_node)
                    {
                        self.add_typeparam(text);
                    }
                    if let Some(default_node) = child.child_by_field_name("default_type") {
                        self.walk_type(default_node);
                    }
                }
                "template_template_parameter_declaration" => {
                    let mut inner = child.walk();
                    for item in child.named_children(&mut inner) {
                        if item.kind() == "type_identifier"
                            && let Some(text) = self.node_text(item)
                        {
                            self.add_typeparam(text);
                        } else if item.kind() == "template_parameter_list" {
                            self.push_frame();
                            self.walk_tparams(item);
                            self.pop_frame();
                        }
                    }
                }
                "parameter_declaration"
                | "optional_parameter_declaration"
                | "variadic_parameter_declaration" => {
                    self.walk_singleparam(child);
                }
                _ => {}
            }
        }
    }

    /// walks a function or lambda `parameter_list`, registering all parameter names in the
    /// active frame and walking their types and default expressions.
    fn walk_params(&mut self, node: Node) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if matches!(
                child.kind(),
                "parameter_declaration"
                    | "optional_parameter_declaration"
                    | "variadic_parameter_declaration"
            ) {
                self.walk_singleparam(child);
            }
        }
    }

    /// processes one parameter declaration, walking its type and default value and binding its
    /// declarator identifier in the active scope frame.
    fn walk_singleparam(&mut self, param: Node) {
        let is_prim = param
            .child_by_field_name("type")
            .is_some_and(Self::is_primtype);
        if let Some(type_node) = param.child_by_field_name("type") {
            self.walk_type(type_node);
        }
        if let Some(default_node) = param.child_by_field_name("default_value") {
            self.walk_node(default_node);
        }
        if let Some(decl_node) = param.child_by_field_name("declarator")
            && let Some(ident) = BundleUtilities::extract_core(decl_node, self.source)
        {
            if is_prim && matches!(decl_node.kind(), "identifier" | "reference_declarator") {
                self.add_prim(&ident);
            } else {
                self.add_local(&ident);
            }
        }
    }

    /// walks a `for_range_loop`, walking the range expression before introducing the loop variable.
    fn walk_forrange(&mut self, node: Node) {
        self.push_frame();
        let is_prim = node
            .child_by_field_name("type")
            .is_some_and(Self::is_primtype);
        if let Some(init) = node.child_by_field_name("initializer") {
            self.walk_node(init);
        }
        if let Some(type_node) = node.child_by_field_name("type") {
            self.walk_type(type_node);
        }
        if let Some(right) = node.child_by_field_name("right") {
            self.walk_node(right);
        }
        if let Some(decl) = node.child_by_field_name("declarator") {
            self.bind_declarator(decl, is_prim);
        }
        if let Some(body) = node.child_by_field_name("body") {
            self.walk_node(body);
        }
        self.pop_frame();
    }

    /// walks a `lambda_expression`, resolving capture initializers in the outer scope before
    /// pushing the lambda scope frame.
    fn walk_lambda(&mut self, node: Node) {
        let mut captured = Vec::new();
        if let Some(captures) = node.child_by_field_name("captures") {
            let mut cursor = captures.walk();
            for item in captures.named_children(&mut cursor) {
                match item.kind() {
                    "identifier" => {
                        if let Some(text) = self.node_text(item) {
                            captured.push(text.to_string());
                        }
                    }
                    "lambda_capture_initializer" => {
                        if let Some(right) = item.child_by_field_name("right") {
                            self.walk_node(right);
                        }
                        if let Some(left) = item.child_by_field_name("left")
                            && let Some(text) = self.node_text(left)
                        {
                            captured.push(text.to_string());
                        }
                    }
                    "qualified_identifier" => self.walk_node(item),
                    _ => {}
                }
            }
        }

        self.push_frame();
        for name in captured {
            self.add_local(&name);
        }
        if let Some(tparams) = node.child_by_field_name("template_parameters") {
            self.walk_tparams(tparams);
        }
        if let Some(decl) = node.child_by_field_name("declarator") {
            self.walk_funcdecl(decl);
        }
        if let Some(constraint) = node.child_by_field_name("constraint") {
            self.walk_requires(constraint);
        }
        if let Some(body) = node.child_by_field_name("body") {
            self.walk_node(body);
        }
        self.pop_frame();
    }

    /// walks a `template_declaration`, establishing a template parameter scope frame.
    fn walk_template(&mut self, node: Node) {
        self.push_frame();
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            match child.kind() {
                "template_parameter_list" => self.walk_tparams(child),
                "requires_clause" => self.walk_requires(child),
                "template" | "comment" => {}
                _ => self.walk_node(child),
            }
        }
        self.pop_frame();
    }

    /// walks a `function_definition`, binding its parameter names into a function scope frame.
    fn walk_funcdef(&mut self, node: Node) {
        self.push_frame();
        if let Some(type_node) = node.child_by_field_name("type") {
            self.walk_type(type_node);
        }
        if let Some(decl) = node.child_by_field_name("declarator") {
            self.walk_funcdecl(decl);
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "field_initializer_list" => self.walk_fieldinits(child),
                "requires_clause" => self.walk_requires(child),
                "noexcept" => self.walk_node(child),
                "compound_statement" | "try_statement" => self.walk_node(child),
                _ => {}
            }
        }
        self.pop_frame();
    }

    /// walks a function or method declarator, walking parameter types/defaults and qualifier
    /// scope types while skipping the declared function name.
    fn walk_funcdecl(&mut self, node: Node) {
        match node.kind() {
            "function_declarator" | "abstract_function_declarator" => {
                if let Some(inner) = node.child_by_field_name("declarator") {
                    self.walk_funcdecl(inner);
                }
                if let Some(params) = node.child_by_field_name("parameters") {
                    self.walk_params(params);
                }
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    match child.kind() {
                        "trailing_return_type" => self.walk_type(child),
                        "requires_clause" => self.walk_requires(child),
                        "noexcept" => self.walk_node(child),
                        _ => {}
                    }
                }
            }
            "pointer_declarator" | "array_declarator" | "init_declarator" => {
                if let Some(inner) = node.child_by_field_name("declarator") {
                    self.walk_funcdecl(inner);
                }
            }
            "reference_declarator" | "parenthesized_declarator" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.walk_funcdecl(child);
                }
            }
            "operator_cast" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() != "comment" {
                        self.walk_type(child);
                    }
                }
            }
            "qualified_identifier" => {
                if let Some(scope_node) = node.child_by_field_name("scope") {
                    self.walk_qualscope(node);
                    if let Some(scoped) = Self::parse_scoped(scope_node, self.source) {
                        self.record_type(scoped);
                    }
                }
                if let Some(leaf) = Self::qualified_leaf(node) {
                    self.walk_funcdecl(leaf);
                }
            }
            "template_function" | "template_method" => {
                if let Some(args) = node.child_by_field_name("arguments") {
                    self.walk_targlist(args);
                }
            }
            _ => {}
        }
    }

    /// walks constructor member initializer lists, walking value expressions while treating the
    /// initialized member name as a class member reference.
    fn walk_fieldinits(&mut self, node: Node) {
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

    /// walks a `class_specifier` or `struct_specifier`, pre-populating class fields and methods
    /// into the class scope frame before walking member declarations.
    fn walk_record(&mut self, node: Node) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if child.kind() == "base_class_clause" {
                self.walk_type(child);
            }
        }
        if let Some(body) = node.child_by_field_name("body") {
            self.push_frame();
            self.seed_classframe(body);
            let mut body_cursor = body.walk();
            for item in body.named_children(&mut body_cursor) {
                self.walk_node(item);
            }
            self.pop_frame();
        }
    }

    /// populates the active frame with member field names and method names declared in `body`.
    fn seed_classframe(&mut self, body: Node) {
        let mut cursor = body.walk();
        for item in body.named_children(&mut cursor) {
            self.collect_membername(item);
        }
    }

    /// inspects a single member item in a class body and adds its name to `locals` or
    /// `class_methods`.
    fn collect_membername(&mut self, item: Node) {
        match item.kind() {
            "template_declaration" => {
                let mut cursor = item.walk();
                for child in item.named_children(&mut cursor) {
                    if child.kind() != "template_parameter_list" {
                        self.collect_membername(child);
                    }
                }
            }
            "function_definition" => {
                if let Some(decl) = item.child_by_field_name("declarator")
                    && let Some(name) = BundleUtilities::extract_core(decl, self.source)
                    && let Some(frame) = self.frames.last_mut()
                {
                    frame.class_methods.insert(name);
                }
            }
            "field_declaration" | "declaration" => {
                let mut cursor = item.walk();
                for decl in item.children_by_field_name("declarator", &mut cursor) {
                    let is_fn = Self::has_funcdecl(decl);
                    if let Some(name) = BundleUtilities::extract_core(decl, self.source)
                        && let Some(frame) = self.frames.last_mut()
                    {
                        if is_fn {
                            frame.class_methods.insert(name);
                        } else {
                            frame.locals.insert(name);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// returns whether `decl` represents a member function declarator rather than a data or
    /// function-pointer field.
    pub(super) fn has_funcdecl(decl: Node) -> bool {
        match decl.kind() {
            "function_declarator" => {
                if let Some(inner) = decl.child_by_field_name("declarator") {
                    return inner.kind() != "parenthesized_declarator";
                }
                true
            }
            "pointer_declarator" | "reference_declarator" => {
                let mut cursor = decl.walk();
                decl.named_children(&mut cursor).any(Self::has_funcdecl)
            }
            _ => false,
        }
    }

    /// walks a variable or function prototype `declaration`, binding declared locals in active
    /// scope frames.
    fn walk_decl(&mut self, node: Node) {
        let is_prim = node
            .child_by_field_name("type")
            .is_some_and(Self::is_primtype);
        if let Some(type_node) = node.child_by_field_name("type") {
            self.walk_type(type_node);
        }
        if let Some(val) = node.child_by_field_name("value") {
            self.walk_node(val);
        }
        if let Some(default_val) = node.child_by_field_name("default_value") {
            self.walk_node(default_val);
        }
        let mut cursor = node.walk();
        for decl in node.children_by_field_name("declarator", &mut cursor) {
            if Self::has_funcdecl(decl) {
                self.push_frame();
                self.walk_funcdecl(decl);
                self.pop_frame();
            } else {
                self.walk_vardecl(decl, is_prim);
            }
        }
    }

    /// walks a `field_declaration` inside a struct or class body.
    fn walk_field(&mut self, node: Node) {
        if let Some(type_node) = node.child_by_field_name("type") {
            self.walk_type(type_node);
        }
        let mut cursor = node.walk();
        for decl in node.children_by_field_name("declarator", &mut cursor) {
            if Self::has_funcdecl(decl) {
                self.push_frame();
                self.walk_funcdecl(decl);
                self.pop_frame();
            }
        }
        let mut val_cursor = node.walk();
        for val in node.children_by_field_name("default_value", &mut val_cursor) {
            self.walk_node(val);
        }
    }

    /// walks a variable declarator (including `init_declarator` and structured bindings),
    /// evaluating initializer expressions before binding the declared variable names.
    fn walk_vardecl(&mut self, decl: Node, is_prim: bool) {
        match decl.kind() {
            "init_declarator" => {
                if let Some(val) = decl.child_by_field_name("value") {
                    self.walk_node(val);
                }
                if let Some(inner) = decl.child_by_field_name("declarator") {
                    self.bind_declarator(inner, is_prim);
                }
            }
            "array_declarator" => {
                if let Some(size) = decl.child_by_field_name("size") {
                    self.walk_node(size);
                }
                if let Some(inner) = decl.child_by_field_name("declarator") {
                    self.walk_vardecl(inner, false);
                }
            }
            "structured_binding_declarator" => self.bind_declarator(decl, false),
            _ => self.bind_declarator(decl, is_prim),
        }
    }

    /// extracts declared variable or structured binding names from `decl` into the active frame.
    fn bind_declarator(&mut self, decl: Node, is_prim: bool) {
        if decl.kind() == "structured_binding_declarator" {
            let mut cursor = decl.walk();
            for child in decl.named_children(&mut cursor) {
                if child.kind() == "identifier"
                    && let Some(text) = self.node_text(child)
                {
                    self.add_local(text);
                }
            }
            return;
        }
        if let Some(ident) = BundleUtilities::extract_core(decl, self.source) {
            if is_prim && matches!(decl.kind(), "identifier" | "reference_declarator") {
                self.add_prim(&ident);
            } else {
                self.add_local(&ident);
            }
        }
    }

    /// walks `alias_declaration` or `type_definition` target types into `type_refs`.
    fn walk_typealias(&mut self, node: Node) {
        if let Some(type_node) = node.child_by_field_name("type") {
            self.walk_type(type_node);
        }
    }

    /// walks a `using_declaration`, recording qualified targets unless it is a `using namespace`
    /// directive.
    fn walk_using(&mut self, node: Node) {
        let mut cursor = node.walk();
        let is_dir = node
            .children(&mut cursor)
            .any(|child| !child.is_named() && child.kind() == "namespace");
        if is_dir {
            return;
        }
        let mut named = node.walk();
        for child in node.named_children(&mut named) {
            if matches!(child.kind(), "identifier" | "qualified_identifier")
                && let Some(scoped) = Self::parse_scoped(child, self.source)
            {
                self.record_type(scoped.clone());
                self.record_value(scoped, None);
            }
        }
    }

    /// walks a `requires_clause` or `requires_expression`, recording concept and constraint refs.
    fn walk_requires(&mut self, node: Node) {
        match node.kind() {
            "requires_clause" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.walk_requires(child);
                }
            }
            "requires_expression" => {
                self.push_frame();
                if let Some(params) = node.child_by_field_name("parameters") {
                    self.walk_params(params);
                }
                if let Some(reqs) = node.child_by_field_name("requirements") {
                    self.walk_requires(reqs);
                }
                self.pop_frame();
            }
            "requirement_seq" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.walk_requires(child);
                }
            }
            "type_requirement" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.walk_type(child);
                }
            }
            "compound_requirement" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() == "trailing_return_type" {
                        self.walk_type(child);
                    } else {
                        self.walk_node(child);
                    }
                }
            }
            "constraint_conjunction" | "constraint_disjunction" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.walk_requires(child);
                }
            }
            "template_type" => {
                if let Some(args) = node.child_by_field_name("arguments") {
                    self.walk_targlist(args);
                }
                if let Some(scoped) = Self::parse_scoped(node, self.source) {
                    self.record_type(scoped.clone());
                    self.record_value(scoped, None);
                }
            }
            "qualified_identifier" => {
                self.walk_qualtemplate(node);
                if let Some(scoped) = Self::parse_scoped(node, self.source) {
                    self.record_type(scoped.clone());
                    self.record_value(scoped, None);
                }
            }
            "type_identifier" | "identifier" => {
                if let Some(text) = self.node_text(node) {
                    let scoped = ScopedRef::unqualified(text);
                    self.record_type(scoped.clone());
                    self.record_value(scoped, None);
                }
            }
            _ => self.walk_node(node),
        }
    }

    /// walks a `field_expression` (`obj.field`, `obj->field`, `obj.*ptr`), recording the member
    /// name strictly in `member_refs` while walking the base object expression normally.
    fn walk_fieldexpr(&mut self, node: Node) {
        if let Some(op_node) = node.child_by_field_name("operator")
            && let Some(op_text) = self.node_text(op_node)
            && matches!(op_text, "->" | "->*")
        {
            self.refs.operator_tokens.insert(op_text.to_string());
        }
        if let Some(arg) = node.child_by_field_name("argument") {
            self.walk_node(arg);
        }
        if let Some(field) = node.child_by_field_name("field") {
            self.emit_member(field);
        }
    }

    /// extracts the accessed member identifier from `field` into `member_refs` and walks any
    /// nested template arguments or explicit base scope qualifiers.
    fn emit_member(&mut self, field: Node) {
        match field.kind() {
            "field_identifier" | "operator_name" | "destructor_name" => {
                if let Some(text) = self.node_text(field) {
                    self.refs.member_refs.insert(text.trim().to_string());
                }
            }
            "template_method" => {
                if let Some(args) = field.child_by_field_name("arguments") {
                    self.walk_targlist(args);
                }
                if let Some(name_node) = field.child_by_field_name("name")
                    && let Some(text) = self.node_text(name_node)
                {
                    self.refs.member_refs.insert(text.trim().to_string());
                }
            }
            "dependent_name" => {
                let mut cursor = field.walk();
                for child in field.named_children(&mut cursor) {
                    self.emit_member(child);
                }
            }
            "qualified_identifier" => {
                if let Some(scope_node) = field.child_by_field_name("scope")
                    && let Some(scoped) = Self::parse_scoped(scope_node, self.source)
                {
                    self.record_type(scoped);
                }
                self.walk_qualtemplate(field);
                if let Some(leaf) = Self::qualified_leaf(field) {
                    self.emit_member(leaf);
                }
            }
            _ => {}
        }
    }

    /// walks a `call_expression`, recording `()` in `operator_tokens`, direct call arity on
    /// callee targets, member calls into `member_refs`, and all argument expressions.
    fn walk_call(&mut self, node: Node) {
        self.refs.operator_tokens.insert("()".to_string());

        let mut arg_count = 0usize;
        if let Some(args) = node.child_by_field_name("arguments") {
            let mut cursor = args.walk();
            for arg in args.named_children(&mut cursor) {
                if arg.kind() != "comment" {
                    arg_count += 1;
                    self.walk_node(arg);
                }
            }
        }

        let func = match node.child_by_field_name("function") {
            Some(func) => func,
            None => return,
        };
        match func.kind() {
            "field_expression" => self.walk_fieldexpr(func),
            "identifier" => {
                if let Some(text) = self.node_text(func) {
                    self.record_value(ScopedRef::unqualified(text), Some(arg_count));
                }
            }
            "type_identifier" => {
                if let Some(text) = self.node_text(func) {
                    let scoped = ScopedRef::unqualified(text);
                    self.record_type(scoped.clone());
                    self.record_value(scoped, Some(arg_count));
                }
            }
            "template_function" => {
                if let Some(args) = func.child_by_field_name("arguments") {
                    self.walk_targlist(args);
                }
                if let Some(scoped) = Self::parse_scoped(func, self.source) {
                    self.record_value(scoped, Some(arg_count));
                }
            }
            "template_type" => {
                if let Some(args) = func.child_by_field_name("arguments") {
                    self.walk_targlist(args);
                }
                if let Some(scoped) = Self::parse_scoped(func, self.source) {
                    self.record_type(scoped.clone());
                    self.record_value(scoped, Some(arg_count));
                }
            }
            "qualified_identifier" => {
                self.walk_qualtemplate(func);
                if let Some(scoped) = Self::parse_scoped(func, self.source) {
                    if Self::op_leaf(&scoped.name) {
                        self.refs
                            .operator_tokens
                            .insert(Self::op_symbol(&scoped.name));
                    }
                    self.record_value(scoped, Some(arg_count));
                }
            }
            "operator_name" => {
                if let Some(text) = self.node_text(func) {
                    self.refs.operator_tokens.insert(Self::op_symbol(text));
                    self.record_value(ScopedRef::unqualified(text.trim()), Some(arg_count));
                }
            }
            _ => self.walk_node(func),
        }
    }

    /// walks a `binary_expression`, handling `.*` / `->*` pointer-to-member expressions and
    /// recording operator tokens.
    fn walk_binary(&mut self, node: Node) {
        let op_text = node
            .child_by_field_name("operator")
            .and_then(|op_node| self.node_text(op_node));
        if matches!(op_text, Some(".*" | "->*")) {
            if op_text == Some("->*") {
                self.refs.operator_tokens.insert("->*".to_string());
            }
            if let Some(left) = node.child_by_field_name("left") {
                self.walk_node(left);
            }
            if let Some(right) = node.child_by_field_name("right") {
                if matches!(right.kind(), "identifier" | "field_identifier") {
                    if let Some(text) = self.node_text(right) {
                        self.refs.member_refs.insert(text.to_string());
                    }
                } else {
                    self.walk_node(right);
                }
            }
            return;
        }
        if !self.is_primexpr(node)
            && let Some(text) = op_text
        {
            self.refs.operator_tokens.insert(text.to_string());
        }
        if let Some(left) = node.child_by_field_name("left") {
            self.walk_node(left);
        }
        if let Some(right) = node.child_by_field_name("right") {
            self.walk_node(right);
        }
    }
}
