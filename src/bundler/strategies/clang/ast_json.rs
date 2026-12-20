// author: Walter Linhares
// created: 2026-12-20
// modified: 2026-12-20
//! Clang `-ast-dump=json` declaration graph parser and two-phase reachability resolver.

use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

/// C++ primitive and qualifier keywords ignored during `qualType` fallback token extraction.
const SKIP_TYPES: &[&str] = &[
    "auto",
    "bool",
    "char",
    "char16_t",
    "char32_t",
    "char8_t",
    "class",
    "const",
    "consteval",
    "constexpr",
    "constinit",
    "decltype",
    "double",
    "enum",
    "false",
    "float",
    "inline",
    "int",
    "long",
    "mutable",
    "noexcept",
    "nullptr",
    "restrict",
    "short",
    "signed",
    "sizeof",
    "static",
    "std",
    "struct",
    "template",
    "true",
    "type",
    "typename",
    "union",
    "unsigned",
    "using",
    "virtual",
    "void",
    "volatile",
    "wchar_t",
];

/// source location span extracted from a Clang AST declaration node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclSpan {
    /// canonical path of the original source file containing this declaration.
    pub file: PathBuf,

    /// inclusive start byte offset in `file` when reported by Clang.
    pub begin: Option<usize>,

    /// exclusive end byte offset in `file` when reported by Clang.
    pub end: Option<usize>,

    /// 1-based start line number in `file` when reported by Clang.
    pub line: Option<usize>,
}

/// indexed declaration node in the Clang AST dependency graph.
#[derive(Debug, Clone)]
pub struct DeclNode {
    /// Clang hexadecimal declaration identifier (`0x...`).
    pub id: String,

    /// Clang AST node kind (e.g. `FunctionDecl`, `CXXRecordDecl`, `CXXMethodDecl`).
    pub kind: String,

    /// declared symbol name, or empty string for unnamed declarations.
    pub name: String,

    /// canonical source file path resolved for this declaration.
    pub file: Option<PathBuf>,

    /// source byte and line span when located in a file.
    pub span: Option<DeclSpan>,

    /// enclosing parent declaration identifier.
    pub parent: Option<String>,

    /// previous redeclaration identifier along `previousDecl` chains.
    pub previous: Option<String>,

    /// whether this declaration resides in the entry file or a local header.
    pub is_local: bool,

    /// whether Clang marked this declaration implicit.
    pub is_implicit: bool,

    /// whether this method or destructor is virtual, override, final, or pure virtual.
    pub is_virtual: bool,

    /// whether this declaration is an unconditional reachability root.
    pub is_root: bool,

    /// whether this node declares a template (`FunctionTemplateDecl`, `ClassTemplateDecl`, etc.).
    pub is_template: bool,

    /// whether this node is an explicit, partial, or instantiated template specialization.
    pub is_spec: bool,

    /// enclosing template declaration identifier when `is_spec` is true.
    pub primary_id: Option<String>,

    /// direct declaration identifiers required when this node is reachable.
    pub deps: HashSet<String>,

    /// non-dependent phase-1 identifiers resolved on primary template definitions.
    pub phase_one: HashSet<String>,

    /// type identifier tokens extracted from `qualType` and `desugaredQualType` descriptors.
    pub type_names: HashSet<String>,
}

/// internal kind tag tracking whether a declaration is top-level, a class member, or nested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeclScope {
    /// top-level translation unit, namespace, or linkage declaration.
    TopLevel,
    /// member declaration inside a struct, class, or specialization body.
    ClassMember,
    /// template primary child or internal node.
    Internal,
}

/// internal parsing state carried while walking Clang's JSON AST in pre-order.
struct WalkState<'a> {
    /// canonical paths of entry and local header files.
    local_files: &'a HashSet<PathBuf>,
    /// canonical path of the entry translation unit.
    entry_file: PathBuf,
    /// mirror path to original canonical path mapping when `--strip-local` mirrored files.
    path_map: &'a HashMap<PathBuf, PathBuf>,
    /// memoized raw file path to canonical path lookup cache.
    file_cache: HashMap<String, PathBuf>,
    /// running file cursor inherited across nodes omitting unchanged `file` fields.
    current_file: Option<PathBuf>,
    /// running line cursor inherited across nodes omitting unchanged `line` fields.
    current_line: Option<usize>,
    /// active enclosing namespace and record scope names for qualified type indexing.
    scope_stack: Vec<String>,
    /// whether all local top-level entry declarations are seeded as roots.
    keep_entry: bool,
    /// indexed declaration nodes keyed by Clang hex ID.
    nodes: HashMap<String, DeclNode>,
    /// insertion order of declaration IDs for deterministic iteration.
    order: Vec<String>,
    /// structural scope classification per declaration ID.
    scopes: HashMap<String, DeclScope>,
    /// child declaration IDs keyed by enclosing parent declaration ID.
    children: HashMap<String, Vec<String>>,
    /// primary child declaration ID keyed by template declaration ID.
    primary_map: HashMap<String, String>,
    /// unqualified type name mapped to local declaration IDs.
    local_types: HashMap<String, Vec<String>>,
    /// qualified type string (`ns::Type`, `Wrapper<int>`) mapped to local declaration IDs.
    qual_types: HashMap<String, Vec<String>>,
    /// declaration IDs created directly inside a `FriendDecl`.
    friend_decls: HashSet<String>,
    /// member declaration IDs whose Clang flags require retention when owning record is live.
    used_members: HashSet<String>,
    /// reverse `overrides` edges from base method ID to overriding derived method IDs.
    override_map: HashMap<String, Vec<String>>,
}

/// directed semantic declaration graph built from Clang's `-ast-dump=json` output.
pub struct DeclGraph {
    /// indexed declaration nodes keyed by Clang hex identifier.
    nodes: HashMap<String, DeclNode>,

    /// deterministic declaration order matching AST traversal.
    order: Vec<String>,

    /// structural scope classification per declaration identifier.
    scopes: HashMap<String, DeclScope>,

    /// child declaration IDs keyed by parent declaration ID.
    children: HashMap<String, Vec<String>>,

    /// primary template child ID keyed by template declaration ID.
    primary_map: HashMap<String, String>,

    /// unqualified local type name index for `qualType` resolution.
    local_types: HashMap<String, Vec<String>>,

    /// qualified local type name index for `qualType` resolution.
    qual_types: HashMap<String, Vec<String>>,

    /// declaration IDs introduced inside `FriendDecl` nodes.
    friend_decls: HashSet<String>,

    /// member declaration IDs marked used, referenced, defaulted, deleted, or virtual.
    used_members: HashSet<String>,

    /// reverse override map from base method ID to overriding method IDs.
    override_map: HashMap<String, Vec<String>>,
}

impl DeclGraph {
    /// parses Clang JSON AST bytes using direct canonical paths without mirror remapping.
    pub fn parse(
        json_bytes: &[u8],
        local_files: &HashSet<PathBuf>,
        entry_file: &Path,
    ) -> Result<Self> {
        let empty_map = HashMap::new();
        Self::parse_mapped(json_bytes, local_files, entry_file, &empty_map, false)
    }

    /// parses Clang JSON AST bytes with optional mirror `path_map` and `keep_entry` seeding.
    pub fn parse_mapped(
        json_bytes: &[u8],
        local_files: &HashSet<PathBuf>,
        entry_file: &Path,
        path_map: &HashMap<PathBuf, PathBuf>,
        keep_entry: bool,
    ) -> Result<Self> {
        let parse_err = "Failed to parse Clang AST JSON output";
        let root: Value = serde_json::from_slice(json_bytes).context(parse_err)?;
        let canon_entry = entry_file
            .canonicalize()
            .unwrap_or_else(|_| entry_file.to_path_buf());

        let mut state = WalkState {
            local_files,
            entry_file: canon_entry,
            path_map,
            file_cache: HashMap::new(),
            current_file: None,
            current_line: None,
            scope_stack: Vec::new(),
            keep_entry,
            nodes: HashMap::new(),
            order: Vec::new(),
            scopes: HashMap::new(),
            children: HashMap::new(),
            primary_map: HashMap::new(),
            local_types: HashMap::new(),
            qual_types: HashMap::new(),
            friend_decls: HashSet::new(),
            used_members: HashSet::new(),
            override_map: HashMap::new(),
        };

        state.walk_root(&root);

        Ok(Self {
            nodes: state.nodes,
            order: state.order,
            scopes: state.scopes,
            children: state.children,
            primary_map: state.primary_map,
            local_types: state.local_types,
            qual_types: state.qual_types,
            friend_decls: state.friend_decls,
            used_members: state.used_members,
            override_map: state.override_map,
        })
    }

    /// returns the indexed declaration map.
    pub fn nodes(&self) -> &HashMap<String, DeclNode> {
        &self.nodes
    }

    /// computes the transitive closure of reachable declaration IDs starting from root seeds.
    pub fn reachable(&self) -> HashSet<String> {
        let mut prev_rev: HashMap<&str, Vec<&str>> = HashMap::new();
        for node in self.nodes.values() {
            if let Some(prev) = &node.previous
                && !self.friend_decls.contains(&node.id)
                && !self.friend_decls.contains(prev)
            {
                prev_rev
                    .entry(prev.as_str())
                    .or_default()
                    .push(node.id.as_str());
            }
        }

        let mut live = HashSet::new();
        let mut queue = VecDeque::new();
        let mut phase_queued = HashSet::new();

        for id in &self.order {
            if let Some(node) = self.nodes.get(id)
                && node.is_root
                && live.insert(id.clone())
            {
                queue.push_back(id.clone());
            }
        }

        while let Some(curr_id) = queue.pop_front() {
            let node = match self.nodes.get(&curr_id) {
                Some(node) => node,
                None => continue,
            };

            for dep_id in &node.deps {
                Self::enqueue(&self.nodes, dep_id, &mut live, &mut queue);
            }
            for dep_id in &node.phase_one {
                Self::enqueue(&self.nodes, dep_id, &mut live, &mut queue);
            }

            Self::enqueue_types(
                &self.nodes,
                &self.local_types,
                &self.qual_types,
                &node.type_names,
                &mut live,
                &mut queue,
            );

            if let Some(prev_id) = &node.previous
                && !self.friend_decls.contains(&curr_id)
                && !self.friend_decls.contains(prev_id)
            {
                Self::enqueue(&self.nodes, prev_id, &mut live, &mut queue);
            }
            if let Some(next_ids) = prev_rev.get(curr_id.as_str()) {
                for &next_id in next_ids {
                    Self::enqueue(&self.nodes, next_id, &mut live, &mut queue);
                }
            }

            if let Some((parent_id, parent_node)) = node.parent.as_ref().and_then(|parent_id| {
                self.nodes
                    .get(parent_id)
                    .map(|parent_node| (parent_id, parent_node))
            }) && Self::owns_member(&parent_node.kind)
            {
                Self::enqueue(&self.nodes, parent_id, &mut live, &mut queue);
            }

            if let Some(tmpl_id) = &node.primary_id {
                Self::enqueue(&self.nodes, tmpl_id, &mut live, &mut queue);
                if let Some(primary_id) = self.primary_map.get(tmpl_id)
                    && phase_queued.insert(primary_id.clone())
                {
                    Self::enqueue(&self.nodes, primary_id, &mut live, &mut queue);
                    self.queue_phaseone(primary_id, &mut live, &mut queue);
                }
            }

            if node.is_template {
                match self.primary_map.get(&curr_id) {
                    Some(primary_id) if phase_queued.insert(primary_id.clone()) => {
                        Self::enqueue(&self.nodes, primary_id, &mut live, &mut queue);
                        self.queue_phaseone(primary_id, &mut live, &mut queue);
                    }
                    _ => {}
                }
            }

            if Self::is_record(&node.kind) {
                self.queue_members(&curr_id, &mut live, &mut queue);
            }

            if let Some(overriders) = self.override_map.get(&curr_id) {
                for over_id in overriders {
                    let owner_live = self
                        .nodes
                        .get(over_id)
                        .and_then(|over_node| over_node.parent.as_ref())
                        .is_some_and(|owner_id| live.contains(owner_id));
                    if owner_live {
                        Self::enqueue(&self.nodes, over_id, &mut live, &mut queue);
                    }
                }
            }
        }

        live
    }

    /// returns surviving top-level spans and per-file surviving class member spans.
    pub fn surviving_spans(
        &self,
        live_ids: &HashSet<String>,
    ) -> (Vec<DeclSpan>, HashMap<PathBuf, Vec<DeclSpan>>) {
        let mut top_spans = Vec::new();
        let mut member_spans: HashMap<PathBuf, Vec<DeclSpan>> = HashMap::new();

        for id in &self.order {
            if !live_ids.contains(id) {
                continue;
            }
            let node = match self.nodes.get(id) {
                Some(node) => node,
                None => continue,
            };
            if !node.is_local || node.is_implicit {
                continue;
            }
            let span = match &node.span {
                Some(span) => span.clone(),
                None => continue,
            };

            match self.scopes.get(id).copied().unwrap_or(DeclScope::Internal) {
                DeclScope::TopLevel => top_spans.push(span),
                DeclScope::ClassMember => {
                    member_spans
                        .entry(span.file.clone())
                        .or_default()
                        .push(span);
                }
                DeclScope::Internal => {}
            }
        }

        (top_spans, member_spans)
    }

    /// queues fields, virtual methods, and used special members of a reachable record.
    fn queue_members(
        &self,
        record_id: &str,
        live: &mut HashSet<String>,
        queue: &mut VecDeque<String>,
    ) {
        let members = match self.children.get(record_id) {
            Some(members) => members,
            None => return,
        };
        for child_id in members {
            let child = match self.nodes.get(child_id) {
                Some(child) => child,
                None => continue,
            };
            let keep_child = self.used_members.contains(child_id)
                || child.is_virtual
                || child.kind == "FieldDecl"
                || child.kind == "IndirectFieldDecl"
                || child.kind == "StaticAssertDecl"
                || child.kind == "AccessSpecDecl";
            if keep_child {
                Self::enqueue(&self.nodes, child_id, live, queue);
            }
        }
    }

    /// queues `phase_one` dependencies and `type_names` from primary template `primary_id`.
    fn queue_phaseone(
        &self,
        primary_id: &str,
        live: &mut HashSet<String>,
        queue: &mut VecDeque<String>,
    ) {
        let primary = match self.nodes.get(primary_id) {
            Some(node) => node,
            None => return,
        };
        for dep_id in &primary.phase_one {
            Self::enqueue(&self.nodes, dep_id, live, queue);
        }
        Self::enqueue_types(
            &self.nodes,
            &self.local_types,
            &self.qual_types,
            &primary.type_names,
            live,
            queue,
        );
    }

    /// inserts `target_id` into `live` and `queue` when present in `nodes`.
    fn enqueue(
        nodes: &HashMap<String, DeclNode>,
        target_id: &str,
        live: &mut HashSet<String>,
        queue: &mut VecDeque<String>,
    ) {
        if nodes.contains_key(target_id) && live.insert(target_id.to_string()) {
            queue.push_back(target_id.to_string());
        }
    }

    /// resolves `type_names` against `qual_types` (preferred) and `local_types` into `queue`.
    fn enqueue_types(
        nodes: &HashMap<String, DeclNode>,
        local_types: &HashMap<String, Vec<String>>,
        qual_types: &HashMap<String, Vec<String>>,
        type_names: &HashSet<String>,
        live: &mut HashSet<String>,
        queue: &mut VecDeque<String>,
    ) {
        for name in type_names {
            if name.contains("::") {
                if name.starts_with("std::") {
                    continue;
                }
                if let Some(ids) = qual_types.get(name) {
                    for id in ids {
                        Self::enqueue(nodes, id, live, queue);
                    }
                }
                continue;
            }
            if let Some(ids) = qual_types.get(name) {
                for id in ids {
                    Self::enqueue(nodes, id, live, queue);
                }
                continue;
            }
            if let Some(ids) = local_types.get(name) {
                for id in ids {
                    Self::enqueue(nodes, id, live, queue);
                }
            }
        }
    }

    /// returns whether `kind` owns members or template specializations rather than being a namespace.
    fn owns_member(kind: &str) -> bool {
        matches!(
            kind,
            "CXXRecordDecl"
                | "RecordDecl"
                | "EnumDecl"
                | "ClassTemplateDecl"
                | "ClassTemplateSpecializationDecl"
                | "ClassTemplatePartialSpecializationDecl"
                | "FunctionTemplateDecl"
                | "VarTemplateDecl"
                | "TypeAliasTemplateDecl"
        )
    }

    /// returns whether `kind` represents a C++ struct, class, union, or specialization record.
    fn is_record(kind: &str) -> bool {
        matches!(
            kind,
            "CXXRecordDecl"
                | "RecordDecl"
                | "ClassTemplateSpecializationDecl"
                | "ClassTemplatePartialSpecializationDecl"
        )
    }
}

impl<'a> WalkState<'a> {
    /// walks the root `TranslationUnitDecl` node and its top-level children.
    fn walk_root(&mut self, root: &Value) {
        self.update_cursor(root);
        let inner = match root.get("inner").and_then(Value::as_array) {
            Some(items) => items,
            None => return,
        };
        for child in inner {
            self.walk_decl(child, None, Some("TranslationUnitDecl"), None, false, false);
        }
    }

    /// recursively indexes declaration nodes and accumulates semantic edges.
    fn walk_decl(
        &mut self,
        node: &Value,
        parent_id: Option<&str>,
        parent_kind: Option<&str>,
        expr_owner: Option<&str>,
        in_primary: bool,
        in_friend: bool,
    ) {
        self.update_cursor(node);
        let kind = node.get("kind").and_then(Value::as_str).unwrap_or("");

        if kind == "NamespaceDecl" || kind == "LinkageSpecDecl" {
            let ns_name = node
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let pushed = !ns_name.is_empty() && kind == "NamespaceDecl";
            if pushed {
                self.scope_stack.push(ns_name);
            }
            if let Some(inner) = node.get("inner").and_then(Value::as_array) {
                for child in inner {
                    self.walk_decl(
                        child,
                        parent_id,
                        Some(kind),
                        expr_owner,
                        in_primary,
                        in_friend,
                    );
                }
            }
            if pushed {
                self.scope_stack.pop();
            }
            return;
        }

        let id = node.get("id").and_then(Value::as_str);
        let is_decl = kind.ends_with("Decl");

        if !is_decl || id.is_none() {
            if let Some(owner_id) = expr_owner {
                self.collect_expr(node, owner_id, in_primary);
            }
            self.walk_children(
                node,
                parent_id,
                parent_kind,
                expr_owner,
                in_primary,
                in_friend,
            );
            return;
        }

        let decl_id = id.unwrap_or("");
        if let Some(owner_id) = expr_owner
            && matches!(
                kind,
                "ParmVarDecl"
                    | "VarDecl"
                    | "BindingDecl"
                    | "DecompositionDecl"
                    | "NonTypeTemplateParmDecl"
                    | "TemplateTypeParmDecl"
                    | "TemplateTemplateParmDecl"
            )
        {
            self.collect_expr(node, owner_id, in_primary);
            self.walk_children(
                node,
                parent_id,
                parent_kind,
                expr_owner,
                in_primary,
                in_friend,
            );
            return;
        }

        let name = node
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let file = self.current_file.clone();
        let is_local = file
            .as_ref()
            .is_some_and(|path| self.local_files.contains(path));
        let is_implicit = node
            .get("isImplicit")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let span = file.as_ref().and_then(|path| self.extract_span(node, path));
        let previous = node
            .get("previousDecl")
            .and_then(Value::as_str)
            .map(String::from);
        let is_template = matches!(
            kind,
            "FunctionTemplateDecl"
                | "ClassTemplateDecl"
                | "VarTemplateDecl"
                | "TypeAliasTemplateDecl"
        );
        let has_targs = Self::has_targs(node);
        let in_ftmpl = parent_kind == Some("FunctionTemplateDecl");
        let is_spec = matches!(
            kind,
            "ClassTemplateSpecializationDecl"
                | "ClassTemplatePartialSpecializationDecl"
                | "VarTemplateSpecializationDecl"
        ) || (in_ftmpl
            && matches!(
                kind,
                "FunctionDecl"
                    | "CXXMethodDecl"
                    | "CXXConstructorDecl"
                    | "CXXDestructorDecl"
                    | "CXXConversionDecl"
            )
            && (has_targs || self.primary_map.contains_key(parent_id.unwrap_or(""))));

        let is_primary_child = !is_spec
            && matches!(
                parent_kind,
                Some(
                    "FunctionTemplateDecl"
                        | "ClassTemplateDecl"
                        | "VarTemplateDecl"
                        | "TypeAliasTemplateDecl"
                )
            )
            && !matches!(
                kind,
                "TemplateTypeParmDecl" | "NonTypeTemplateParmDecl" | "TemplateTemplateParmDecl"
            );

        if is_primary_child {
            self.link_primary(parent_id, decl_id);
        }

        let primary_id = if is_spec {
            parent_id.map(String::from)
        } else {
            None
        };

        let is_virtual = Self::node_virtual(node);
        let is_top = matches!(
            parent_kind,
            None | Some("TranslationUnitDecl" | "NamespaceDecl" | "LinkageSpecDecl")
        );
        let scope =
            if is_top || (is_spec && span.is_some() && !self.same_span(parent_id, span.as_ref())) {
                DeclScope::TopLevel
            } else if matches!(
                parent_kind,
                Some(
                    "CXXRecordDecl"
                        | "RecordDecl"
                        | "ClassTemplateSpecializationDecl"
                        | "ClassTemplatePartialSpecializationDecl"
                )
            ) {
                DeclScope::ClassMember
            } else {
                DeclScope::Internal
            };

        let is_root = self.compute_root(node, kind, &name, is_top, is_local, file.as_deref());

        if in_friend {
            self.friend_decls.insert(decl_id.to_string());
        }
        let spec_member = matches!(
            parent_kind,
            Some("ClassTemplateSpecializationDecl" | "ClassTemplatePartialSpecializationDecl")
        );
        if Self::member_used(node, is_virtual, spec_member) {
            self.used_members.insert(decl_id.to_string());
        }

        if kind == "UsingShadowDecl" {
            self.link_shadow(node, parent_id, parent_kind, in_primary);
        }

        let mut decl_node = DeclNode {
            id: decl_id.to_string(),
            kind: kind.to_string(),
            name: name.clone(),
            file,
            span,
            parent: parent_id.map(String::from),
            previous,
            is_local,
            is_implicit,
            is_virtual,
            is_root,
            is_template,
            is_spec,
            primary_id,
            deps: HashSet::new(),
            phase_one: HashSet::new(),
            type_names: HashSet::new(),
        };

        self.header_edges(node, &mut decl_node);
        self.index_type(node, &decl_node, scope);

        if let Some(owner_id) = parent_id {
            self.children
                .entry(owner_id.to_string())
                .or_default()
                .push(decl_id.to_string());
        }

        self.insert_node(decl_node, scope);

        let pushed_scope = if !name.is_empty() && DeclGraph::is_record(kind) {
            self.scope_stack.push(name);
            true
        } else {
            false
        };

        let next_primary = in_primary || is_primary_child;
        let next_friend = in_friend || kind == "FriendDecl";
        let next_owner = if is_template
            || matches!(
                kind,
                "FunctionDecl"
                    | "CXXMethodDecl"
                    | "CXXConstructorDecl"
                    | "CXXDestructorDecl"
                    | "CXXConversionDecl"
                    | "VarDecl"
                    | "FieldDecl"
                    | "TypedefDecl"
                    | "TypeAliasDecl"
                    | "EnumDecl"
                    | "StaticAssertDecl"
                    | "ConceptDecl"
                    | "CXXRecordDecl"
                    | "RecordDecl"
                    | "ClassTemplateSpecializationDecl"
                    | "ClassTemplatePartialSpecializationDecl"
            ) {
            Some(decl_id)
        } else {
            expr_owner
        };

        if kind == "FriendDecl" {
            self.walk_children(
                node,
                Some(decl_id),
                Some(kind),
                next_owner,
                next_primary,
                true,
            );
        } else if kind == "FunctionDecl"
            || kind == "CXXMethodDecl"
            || kind == "CXXConstructorDecl"
            || kind == "CXXDestructorDecl"
            || kind == "CXXConversionDecl"
        {
            self.walk_children(
                node,
                Some(decl_id),
                Some(kind),
                Some(decl_id),
                next_primary,
                next_friend,
            );
        } else {
            self.walk_children(
                node,
                Some(decl_id),
                Some(kind),
                next_owner,
                next_primary,
                next_friend,
            );
        }

        if pushed_scope {
            self.scope_stack.pop();
        }
    }

    /// recurses into `inner` array children of `node`.
    fn walk_children(
        &mut self,
        node: &Value,
        parent_id: Option<&str>,
        parent_kind: Option<&str>,
        expr_owner: Option<&str>,
        in_primary: bool,
        in_friend: bool,
    ) {
        if let Some(inner) = node.get("inner").and_then(Value::as_array) {
            for child in inner {
                let child_kind = child.get("kind").and_then(Value::as_str).unwrap_or("");
                match (child_kind, expr_owner) {
                    ("TemplateArgument", Some(owner)) => {
                        self.collect_expr(child, owner, in_primary);
                    }
                    ("CXXCtorInitializer", Some(owner)) => {
                        self.collect_ctor(child, owner, in_primary);
                    }
                    _ => {}
                }
                self.walk_decl(
                    child,
                    parent_id,
                    parent_kind,
                    expr_owner,
                    in_primary,
                    in_friend,
                );
            }
        }
    }

    /// extracts `CXXCtorInitializer` target fields and nested expressions.
    fn collect_ctor(&mut self, node: &Value, owner_id: &str, in_primary: bool) {
        if let Some(id) = Self::nested_id(node, "anyInit") {
            self.add_edge(owner_id, &id, in_primary);
        }
        if let Some(base_init) = node.get("baseInit") {
            self.collect_typeobj(base_init, owner_id, in_primary);
        }
    }

    /// extracts semantic dependency edges from expressions, type nodes, and attributes.
    fn collect_expr(&mut self, node: &Value, owner_id: &str, in_primary: bool) {
        let kind = node.get("kind").and_then(Value::as_str).unwrap_or("");

        if matches!(
            kind,
            "OverloadExpr"
                | "UnresolvedLookupExpr"
                | "UnresolvedMemberExpr"
                | "CXXDependentScopeMemberExpr"
                | "DependentScopeDeclRefExpr"
        ) {
            return;
        }

        if let Some(type_obj) = node.get("type") {
            self.collect_typeobj(type_obj, owner_id, in_primary);
        }
        if let Some(arg_type) = node.get("argType") {
            self.collect_typeobj(arg_type, owner_id, in_primary);
        }
        if let Some(ctor_type) = node.get("ctorType") {
            self.collect_typeobj(ctor_type, owner_id, in_primary);
        }

        match kind {
            "DeclRefExpr" => {
                if let Some(ref_id) = Self::nested_id(node, "referencedDecl") {
                    self.add_edge(owner_id, &ref_id, in_primary);
                }
                if let Some(found_id) = Self::nested_id(node, "foundReferencedDecl") {
                    self.add_edge(owner_id, &found_id, in_primary);
                }
            }
            "MemberExpr" => {
                if let Some(mem_id) = node.get("referencedMemberDecl").and_then(Value::as_str) {
                    self.add_edge(owner_id, mem_id, in_primary);
                }
            }
            "CXXConstructExpr" | "CXXTemporaryObjectExpr" => {
                if let Some(ctor_id) = Self::nested_id(node, "ctor") {
                    self.add_edge(owner_id, &ctor_id, in_primary);
                }
                if let Some(ref_id) = Self::nested_id(node, "referencedDecl") {
                    self.add_edge(owner_id, &ref_id, in_primary);
                }
                if let Some(decl_id) = Self::nested_id(node, "decl") {
                    self.add_edge(owner_id, &decl_id, in_primary);
                }
            }
            "RecordType"
            | "EnumType"
            | "TypedefType"
            | "TemplateSpecializationType"
            | "InjectedClassNameType"
            | "UsingType" => {
                if let Some(decl_id) = Self::nested_id(node, "decl") {
                    self.add_edge(owner_id, &decl_id, in_primary);
                }
            }
            "UsingShadowDecl" | "UsingDecl" => {
                if let Some(target_id) = Self::nested_id(node, "target") {
                    self.add_edge(owner_id, &target_id, in_primary);
                }
            }
            "TemplateArgument" => {
                if let Some(decl_id) = Self::nested_id(node, "decl") {
                    self.add_edge(owner_id, &decl_id, in_primary);
                }
            }
            "ConceptSpecializationExpr" => {
                if let Some(concept_id) = Self::nested_id(node, "namedConcept") {
                    self.add_edge(owner_id, &concept_id, in_primary);
                }
                if let Some(tmpl_id) = Self::nested_id(node, "templateDecl") {
                    self.add_edge(owner_id, &tmpl_id, in_primary);
                }
            }
            "UnaryExprOrTypeTraitExpr" => {
                if let Some(arg_type) = node.get("argType") {
                    self.collect_typeobj(arg_type, owner_id, in_primary);
                }
            }
            "LambdaExpr" => {
                self.collect_lambda(node, owner_id, in_primary);
            }
            _ => {}
        }
    }

    /// links a child `UsingShadowDecl` target onto its enclosing `UsingDecl`.
    fn link_shadow(
        &mut self,
        node: &Value,
        parent_id: Option<&str>,
        parent_kind: Option<&str>,
        in_primary: bool,
    ) {
        if parent_kind != Some("UsingDecl") {
            return;
        }
        let owner_id = match parent_id {
            Some(owner) => owner,
            None => return,
        };
        if let Some(target_id) = Self::nested_id(node, "target") {
            self.add_edge(owner_id, &target_id, in_primary);
        }
    }

    /// connects a `LambdaExpr`'s enclosing declaration to its closure record and `operator()`.
    fn collect_lambda(&mut self, node: &Value, owner_id: &str, in_primary: bool) {
        let inner = match node.get("inner").and_then(Value::as_array) {
            Some(items) => items,
            None => return,
        };
        for child in inner {
            let child_kind = child.get("kind").and_then(Value::as_str).unwrap_or("");
            if child_kind != "CXXRecordDecl" {
                continue;
            }
            if let Some(rec_id) = child.get("id").and_then(Value::as_str) {
                self.add_edge(owner_id, rec_id, in_primary);
            }
            let rec_inner = match child.get("inner").and_then(Value::as_array) {
                Some(items) => items,
                None => continue,
            };
            for member in rec_inner {
                let mem_kind = member.get("kind").and_then(Value::as_str).unwrap_or("");
                if !matches!(
                    mem_kind,
                    "CXXMethodDecl" | "CXXConversionDecl" | "FunctionTemplateDecl"
                ) {
                    continue;
                }
                if let Some(mem_id) = member.get("id").and_then(Value::as_str) {
                    self.add_edge(owner_id, mem_id, in_primary);
                }
            }
        }
    }

    /// extracts `typeAliasDeclId` and type identifier tokens from a Clang `type` JSON object.
    fn collect_typeobj(&mut self, type_obj: &Value, owner_id: &str, in_primary: bool) {
        if let Some(alias_id) = type_obj.get("typeAliasDeclId").and_then(Value::as_str) {
            self.add_edge(owner_id, alias_id, in_primary);
        }
        let mut names = HashSet::new();
        if let Some(qual) = type_obj.get("qualType").and_then(Value::as_str) {
            Self::extract_typenames(qual, &mut names);
        }
        if let Some(desugared) = type_obj.get("desugaredQualType").and_then(Value::as_str) {
            Self::extract_typenames(desugared, &mut names);
        }
        if let Some(owner) = self.nodes.get_mut(owner_id) {
            owner.type_names.extend(names);
        }
    }

    /// records the first non-parameter declaration child of a template as its primary body.
    fn link_primary(&mut self, parent_id: Option<&str>, decl_id: &str) {
        if let Some(tmpl_id) = parent_id {
            self.primary_map
                .entry(tmpl_id.to_string())
                .or_insert_with(|| decl_id.to_string());
        }
    }

    /// extracts declaration-level edges (`type`, `bases`, `overrides`, `UsingShadowDecl` target).
    fn header_edges(&mut self, node: &Value, decl_node: &mut DeclNode) {
        if let Some(type_obj) = node.get("type") {
            if let Some(alias_id) = type_obj.get("typeAliasDeclId").and_then(Value::as_str) {
                decl_node.deps.insert(alias_id.to_string());
            }
            if let Some(qual) = type_obj.get("qualType").and_then(Value::as_str) {
                Self::extract_typenames(qual, &mut decl_node.type_names);
            }
            if let Some(desugared) = type_obj.get("desugaredQualType").and_then(Value::as_str) {
                Self::extract_typenames(desugared, &mut decl_node.type_names);
            }
        }

        if let Some(bases) = node.get("bases").and_then(Value::as_array) {
            for base in bases {
                if let Some(base_type) = base.get("type") {
                    if let Some(alias_id) = base_type.get("typeAliasDeclId").and_then(Value::as_str)
                    {
                        decl_node.deps.insert(alias_id.to_string());
                    }
                    if let Some(qual) = base_type.get("qualType").and_then(Value::as_str) {
                        Self::extract_typenames(qual, &mut decl_node.type_names);
                    }
                    if let Some(desugared) =
                        base_type.get("desugaredQualType").and_then(Value::as_str)
                    {
                        Self::extract_typenames(desugared, &mut decl_node.type_names);
                    }
                }
            }
        }

        if let Some(overrides) = node.get("overrides").and_then(Value::as_array) {
            for entry in overrides {
                if let Some(base_id) = entry.get("id").and_then(Value::as_str) {
                    decl_node.deps.insert(base_id.to_string());
                    self.override_map
                        .entry(base_id.to_string())
                        .or_default()
                        .push(decl_node.id.clone());
                }
            }
        }

        if let Some(target_id) = Self::nested_id(node, "target") {
            decl_node.deps.insert(target_id);
        }
    }

    /// adds a dependency ID to `owner_id`'s `phase_one` or `deps` set.
    fn add_edge(&mut self, owner_id: &str, target_id: &str, in_primary: bool) {
        if let Some(owner) = self.nodes.get_mut(owner_id) {
            if in_primary {
                owner.phase_one.insert(target_id.to_string());
            } else {
                owner.deps.insert(target_id.to_string());
            }
        }
    }

    /// indexes local type declarations by unqualified and qualified names for `qualType` lookup.
    fn index_type(&mut self, node: &Value, decl_node: &DeclNode, scope: DeclScope) {
        if !decl_node.is_local || decl_node.is_implicit || decl_node.name.is_empty() {
            return;
        }
        let is_type = matches!(
            decl_node.kind.as_str(),
            "CXXRecordDecl"
                | "RecordDecl"
                | "EnumDecl"
                | "TypedefDecl"
                | "TypeAliasDecl"
                | "ClassTemplateDecl"
                | "TypeAliasTemplateDecl"
                | "ClassTemplateSpecializationDecl"
                | "ClassTemplatePartialSpecializationDecl"
        );
        if !is_type {
            return;
        }

        if decl_node.kind == "ClassTemplateSpecializationDecl" {
            if scope != DeclScope::TopLevel {
                return;
            }
            let spec_qual = Self::spec_name(node, &decl_node.name);
            if let Some(full_spec) = spec_qual {
                let mut qualified = self.scope_stack.clone();
                qualified.push(full_spec.clone());
                self.qual_types
                    .entry(qualified.join("::"))
                    .or_default()
                    .push(decl_node.id.clone());
                self.qual_types
                    .entry(full_spec)
                    .or_default()
                    .push(decl_node.id.clone());
            }
            return;
        }

        if scope == DeclScope::TopLevel {
            self.local_types
                .entry(decl_node.name.clone())
                .or_default()
                .push(decl_node.id.clone());
        }

        if !self.scope_stack.is_empty() {
            let mut full = self.scope_stack.clone();
            full.push(decl_node.name.clone());
            self.qual_types
                .entry(full.join("::"))
                .or_default()
                .push(decl_node.id.clone());
        }
    }

    /// builds a normalized `Name<Arg1,Arg2>` key for an explicit class template specialization.
    fn spec_name(node: &Value, base_name: &str) -> Option<String> {
        let inner = node.get("inner").and_then(Value::as_array)?;
        let mut args = Vec::new();
        for child in inner {
            if child.get("kind").and_then(Value::as_str) != Some("TemplateArgument") {
                continue;
            }
            if let Some(qual) = child
                .get("type")
                .and_then(|obj| obj.get("qualType"))
                .and_then(Value::as_str)
            {
                args.push(qual.split_whitespace().collect::<Vec<_>>().join(" "));
            }
        }
        if args.is_empty() {
            None
        } else {
            Some(format!("{base_name}<{}>", args.join(",")))
        }
    }

    /// merges a re-encountered declaration node (such as an explicit specialization forward-stub
    /// followed by its definition) or inserts a new node.
    fn insert_node(&mut self, incoming: DeclNode, scope: DeclScope) {
        if let Some(existing) = self.nodes.get_mut(&incoming.id) {
            if existing.span.is_none() && incoming.span.is_some() {
                existing.span = incoming.span;
                existing.file = incoming.file;
                existing.is_local = incoming.is_local;
                existing.is_implicit = incoming.is_implicit;
                self.scopes.insert(incoming.id.clone(), scope);
            }
            if existing.previous.is_none() {
                existing.previous = incoming.previous;
            }
            existing.is_root |= incoming.is_root;
            existing.is_virtual |= incoming.is_virtual;
            existing.deps.extend(incoming.deps);
            existing.phase_one.extend(incoming.phase_one);
            existing.type_names.extend(incoming.type_names);
            return;
        }

        let id = incoming.id.clone();
        self.order.push(id.clone());
        self.scopes.insert(id.clone(), scope);
        self.nodes.insert(id, incoming);
    }

    /// checks whether a specialization node shares the exact same source span as its template.
    fn same_span(&self, parent_id: Option<&str>, span: Option<&DeclSpan>) -> bool {
        let owner_id = match parent_id {
            Some(id) => id,
            None => return false,
        };
        let curr = match span {
            Some(span) => span,
            None => return false,
        };
        let parent_span = match self.nodes.get(owner_id).and_then(|node| node.span.as_ref()) {
            Some(span) => span,
            None => return false,
        };
        parent_span.file == curr.file && parent_span.begin == curr.begin
    }

    /// determines whether `node` must be seeded as an unconditional reachability root.
    fn compute_root(
        &self,
        node: &Value,
        kind: &str,
        name: &str,
        is_top: bool,
        is_local: bool,
        file: Option<&Path>,
    ) -> bool {
        if !is_local {
            return false;
        }
        let in_entry = file == Some(self.entry_file.as_path());
        if self.keep_entry && in_entry && is_top {
            return true;
        }
        if is_top && in_entry && Self::is_macroexp(node) {
            return true;
        }
        if kind == "FunctionDecl"
            && is_top
            && in_entry
            && matches!(
                name,
                "operator new" | "operator new[]" | "operator delete" | "operator delete[]"
            )
        {
            return true;
        }
        if kind == "FunctionDecl" && name == "main" && in_entry {
            return true;
        }
        if kind == "StaticAssertDecl" && in_entry {
            return true;
        }
        if Self::has_rootattr(node) {
            return true;
        }
        if kind == "VarDecl" && is_top {
            return Self::is_dynamicvar(node);
        }
        false
    }

    /// returns whether `node` was expanded from a preprocessor macro invocation.
    fn is_macroexp(node: &Value) -> bool {
        let in_loc = node
            .get("loc")
            .and_then(|loc| loc.get("expansionLoc"))
            .is_some();
        let in_range = node
            .get("range")
            .and_then(|range| range.get("begin"))
            .and_then(|begin| begin.get("expansionLoc"))
            .is_some();
        in_loc || in_range
    }

    /// returns whether `node` carries `ConstructorAttr`, `DestructorAttr`, or `InitPriorityAttr`.
    fn has_rootattr(node: &Value) -> bool {
        let inner = match node.get("inner").and_then(Value::as_array) {
            Some(items) => items,
            None => return false,
        };
        for child in inner {
            let child_kind = child.get("kind").and_then(Value::as_str).unwrap_or("");
            if matches!(
                child_kind,
                "ConstructorAttr" | "DestructorAttr" | "InitPriorityAttr"
            ) {
                return true;
            }
        }
        false
    }

    /// returns whether a global or namespace-scope `VarDecl` has a non-trivial dynamic initializer.
    fn is_dynamicvar(node: &Value) -> bool {
        let is_constexpr = node
            .get("constexpr")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || node
                .get("isConstexpr")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        if is_constexpr {
            return false;
        }
        let init_kind = node.get("init").and_then(Value::as_str).unwrap_or("");
        if init_kind == "call" {
            return true;
        }
        Self::has_dynamicexpr(node)
    }

    /// checks whether an AST subtree contains runtime call, construct, lambda, or new expressions.
    fn has_dynamicexpr(node: &Value) -> bool {
        let kind = node.get("kind").and_then(Value::as_str).unwrap_or("");
        if matches!(
            kind,
            "CallExpr"
                | "CXXConstructExpr"
                | "CXXTemporaryObjectExpr"
                | "LambdaExpr"
                | "CXXNewExpr"
                | "CXXOperatorCallExpr"
                | "CXXMemberCallExpr"
        ) {
            return true;
        }
        let inner = match node.get("inner").and_then(Value::as_array) {
            Some(items) => items,
            None => return false,
        };
        inner.iter().any(Self::has_dynamicexpr)
    }

    /// returns whether `node` is virtual, pure virtual, or carries `OverrideAttr`/`FinalAttr`.
    fn node_virtual(node: &Value) -> bool {
        if node
            .get("virtual")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || node.get("pure").and_then(Value::as_bool).unwrap_or(false)
        {
            return true;
        }
        if node
            .get("overrides")
            .and_then(Value::as_array)
            .is_some_and(|list| !list.is_empty())
        {
            return true;
        }
        let inner = match node.get("inner").and_then(Value::as_array) {
            Some(items) => items,
            None => return false,
        };
        inner.iter().any(|child| {
            matches!(
                child.get("kind").and_then(Value::as_str),
                Some("OverrideAttr" | "FinalAttr")
            )
        })
    }

    /// checks whether a class member declaration is marked used, defaulted, deleted, or virtual.
    fn member_used(node: &Value, is_virtual: bool, spec_member: bool) -> bool {
        if is_virtual {
            return true;
        }
        let is_used = node.get("isUsed").and_then(Value::as_bool).unwrap_or(false);
        let is_referenced = node
            .get("isReferenced")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let is_deleted = node
            .get("explicitlyDeleted")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let is_defaulted = node.get("explicitlyDefaulted").is_some();
        let kind = node.get("kind").and_then(Value::as_str).unwrap_or("");
        let name = node.get("name").and_then(Value::as_str).unwrap_or("");
        let is_special = matches!(
            kind,
            "CXXConstructorDecl" | "CXXDestructorDecl" | "CXXConversionDecl"
        ) || (kind == "CXXMethodDecl" && name == "operator=");
        if is_special {
            return is_used || is_referenced || is_deleted || is_defaulted;
        }
        if kind == "CXXMethodDecl" {
            if is_deleted || is_defaulted {
                return true;
            }
            if spec_member {
                return is_used || is_referenced;
            }
        }
        false
    }

    /// checks whether a node's `inner` contains any `TemplateArgument` child.
    fn has_targs(node: &Value) -> bool {
        let inner = match node.get("inner").and_then(Value::as_array) {
            Some(items) => items,
            None => return false,
        };
        inner
            .iter()
            .any(|child| child.get("kind").and_then(Value::as_str) == Some("TemplateArgument"))
    }

    /// extracts `obj[field]["id"]` as an owned `String` when present.
    fn nested_id(node: &Value, field: &str) -> Option<String> {
        node.get(field)
            .and_then(|sub| sub.get("id"))
            .and_then(Value::as_str)
            .map(String::from)
    }

    /// updates the running `current_file` and `current_line` cursors from `node`.
    fn update_cursor(&mut self, node: &Value) {
        let loc = node.get("loc");
        let begin = node.get("range").and_then(|range| range.get("begin"));

        let file_str = Self::pick_field(loc, begin, "file");
        if let Some(raw_file) = file_str {
            let resolved = self.resolve_file(raw_file);
            self.current_file = Some(resolved);
        }

        let line_num = Self::pick_line(loc, begin);
        if let Some(line) = line_num {
            self.current_line = Some(line);
        }
    }

    /// locates a string field inside `loc` or `range.begin` including expansion and spelling sites.
    fn pick_field<'v>(
        loc: Option<&'v Value>,
        begin: Option<&'v Value>,
        field: &str,
    ) -> Option<&'v str> {
        let candidates = [
            loc.and_then(|obj| obj.get(field)).and_then(Value::as_str),
            loc.and_then(|obj| obj.get("expansionLoc"))
                .and_then(|exp| exp.get(field))
                .and_then(Value::as_str),
            begin.and_then(|obj| obj.get(field)).and_then(Value::as_str),
            begin
                .and_then(|obj| obj.get("expansionLoc"))
                .and_then(|exp| exp.get(field))
                .and_then(Value::as_str),
            loc.and_then(|obj| obj.get("spellingLoc"))
                .and_then(|sp| sp.get(field))
                .and_then(Value::as_str),
        ];
        candidates.into_iter().flatten().next()
    }

    /// locates a 1-based line number inside `loc` or `range.begin`.
    fn pick_line(loc: Option<&Value>, begin: Option<&Value>) -> Option<usize> {
        let candidates = [
            loc.and_then(|obj| obj.get("line")).and_then(Value::as_u64),
            loc.and_then(|obj| obj.get("expansionLoc"))
                .and_then(|exp| exp.get("line"))
                .and_then(Value::as_u64),
            begin
                .and_then(|obj| obj.get("line"))
                .and_then(Value::as_u64),
            begin
                .and_then(|obj| obj.get("expansionLoc"))
                .and_then(|exp| exp.get("line"))
                .and_then(Value::as_u64),
        ];
        candidates
            .into_iter()
            .flatten()
            .next()
            .map(|val| val as usize)
    }

    /// canonicalizes and remaps `raw_path` using the memoized `file_cache` and `path_map`.
    fn resolve_file(&mut self, raw_path: &str) -> PathBuf {
        if let Some(cached) = self.file_cache.get(raw_path) {
            return cached.clone();
        }
        let path_obj = Path::new(raw_path);
        let canon = path_obj
            .canonicalize()
            .unwrap_or_else(|_| path_obj.to_path_buf());
        let mapped = match self.path_map.get(&canon) {
            Some(orig) => orig.clone(),
            None => canon,
        };
        self.file_cache.insert(raw_path.to_string(), mapped.clone());
        mapped
    }

    /// extracts byte offsets and line number for `node` into a `DeclSpan`.
    fn extract_span(&self, node: &Value, file: &Path) -> Option<DeclSpan> {
        let range = node.get("range");
        let begin_obj = range.and_then(|obj| obj.get("begin"));
        let end_obj = range.and_then(|obj| obj.get("end"));

        let begin = Self::pick_offset(begin_obj, false);
        let end = Self::pick_offset(end_obj, true);
        let line = self.current_line;

        if begin.is_none() && end.is_none() && line.is_none() {
            return None;
        }
        Some(DeclSpan {
            file: file.to_path_buf(),
            begin,
            end,
            line,
        })
    }

    /// reads `offset` (plus `tokLen` when `include_tok` is true) from a Clang range endpoint.
    fn pick_offset(endpoint: Option<&Value>, include_tok: bool) -> Option<usize> {
        let obj = endpoint?;
        let direct = obj.get("offset").and_then(Value::as_u64);
        let target_obj = match direct {
            Some(_) => obj,
            None => obj.get("expansionLoc")?,
        };
        let offset = target_obj.get("offset").and_then(Value::as_u64)? as usize;
        if include_tok {
            let tok_len = target_obj
                .get("tokLen")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            Some(offset + tok_len)
        } else {
            Some(offset)
        }
    }

    /// extracts qualified, template-specialized, and bare type tokens from `type_text`.
    fn extract_typenames(type_text: &str, out: &mut HashSet<String>) {
        let trimmed = type_text.trim();
        if trimmed.is_empty() || trimmed.starts_with('(') {
            return;
        }

        let compact: String = trimmed
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect();
        if let (Some(open_pos), Some(close_pos)) = (compact.find('<'), compact.rfind('>'))
            && open_pos < close_pos
        {
            let head = compact[..open_pos].trim_start_matches("::");
            let tail = &compact[open_pos..=close_pos];
            if !head.is_empty() && !head.starts_with("std::") {
                out.insert(format!("{head}{tail}"));
            }
        }

        let mut token = String::new();
        for character in type_text.chars() {
            let is_part = character.is_ascii_alphanumeric() || character == '_' || character == ':';
            if is_part {
                token.push(character);
            } else if !token.is_empty() {
                Self::push_typetoken(&token, out);
                token.clear();
            }
        }
        if !token.is_empty() {
            Self::push_typetoken(&token, out);
        }
    }

    /// pushes qualified (non-`std`) and unqualified type identifiers from `raw_token` into `out`.
    fn push_typetoken(raw_token: &str, out: &mut HashSet<String>) {
        let clean = raw_token.trim_matches(':');
        if clean.is_empty() {
            return;
        }
        if clean.contains("::") {
            if !clean.starts_with("std::") && !SKIP_TYPES.contains(&clean) {
                out.insert(clean.to_string());
            }
        } else if Self::valid_typeident(clean) {
            out.insert(clean.to_string());
        }
    }

    /// returns whether `ident` is a non-keyword C++ identifier eligible as a type token.
    fn valid_typeident(ident: &str) -> bool {
        let first = match ident.chars().next() {
            Some(first) => first,
            None => return false,
        };
        if !first.is_ascii_alphabetic() && first != '_' {
            return false;
        }
        !SKIP_TYPES.contains(&ident)
    }
}
