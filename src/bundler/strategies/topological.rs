use super::BundleStrategy;
use crate::bundler::comment::strip_comments;
use crate::bundler::resolver::{Resolver, parse_include};
use anyhow::{Context, Result, bail};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Bundles C++ source files by topologically inlining `#include` dependencies in DFS post-order
/// while deduplicating visited files and hoisting system headers.
pub struct TopologicalInliner {
    /// Canonical paths of headers whose contents have already been emitted.
    emitted: HashSet<PathBuf>,
    /// Active DFS recursion stack used to detect circular `#include` graphs.
    call_stack: HashSet<PathBuf>,
    /// Unresolved system or external `#include` targets hoisted to the bundle header.
    system_includes: HashSet<String>,
}

impl Default for TopologicalInliner {
    fn default() -> Self {
        Self::new()
    }
}

impl TopologicalInliner {
    /// Creates an empty [`TopologicalInliner`] state.
    pub fn new() -> Self {
        Self {
            emitted: HashSet::new(),
            call_stack: HashSet::new(),
            system_includes: HashSet::new(),
        }
    }

    /// Recursively visits `file`, detects cycles, and appends non-include lines to `output`.
    fn dfs(&mut self, file: &Path, resolver: &Resolver, output: &mut String) -> Result<()> {
        let canon = file.canonicalize().unwrap_or_else(|_| file.to_path_buf());

        if self.emitted.contains(&canon) {
            return Ok(());
        }
        if !self.call_stack.insert(canon.clone()) {
            bail!(
                "Circular #include dependency detected involving: {}",
                canon.display()
            );
        }

        let raw_content = fs::read_to_string(&canon)
            .with_context(|| format!("Failed to read source: {}", canon.display()))?;

        let cleaned_content = strip_comments(&raw_content);

        for (raw_line, clean_line) in raw_content.lines().zip(cleaned_content.lines()) {
            self.process_line(raw_line, clean_line, &canon, resolver, output)?;
        }

        self.call_stack.remove(&canon);
        self.emitted.insert(canon);
        Ok(())
    }

    /// Processes a single line, recursively inlining resolved headers or recording system includes.
    fn process_line(
        &mut self,
        raw_line: &str,
        clean_line: &str,
        current_file: &Path,
        resolver: &Resolver,
        out: &mut String,
    ) -> Result<()> {
        let trimmed_clean = clean_line.trim();

        if trimmed_clean.starts_with("#pragma once") {
            return Ok(());
        }

        if let Some(inc) = parse_include(trimmed_clean) {
            if let Some(resolved_path) = resolver.resolve(&inc, current_file) {
                self.dfs(&resolved_path, resolver, out)?;
            } else {
                let formatted = Self::format_include(&inc.path, inc.is_quote);
                self.system_includes.insert(formatted);
            }
            return Ok(());
        }

        out.push_str(raw_line);
        out.push('\n');
        Ok(())
    }

    /// Formats an unresolved include target back into `"..."` or `<...>` syntax.
    fn format_include(path: &str, is_quote: bool) -> String {
        if is_quote {
            format!("\"{path}\"")
        } else {
            format!("<{path}>")
        }
    }
}

impl BundleStrategy for TopologicalInliner {
    /// Inlines all local headers reachable from `entry` and emits hoisted system headers first.
    fn bundle(&mut self, entry: &Path, resolver: &Resolver) -> Result<String> {
        let mut body = String::new();
        self.dfs(entry, resolver, &mut body)?;

        let mut sys_list: Vec<_> = self.system_includes.iter().cloned().collect();
        sys_list.sort();

        let mut final_bundle = String::new();
        final_bundle
            .push_str("// ====================================================================\n");
        final_bundle.push_str("// Bundled by Argonaut\n");
        final_bundle.push_str(
            "// ====================================================================\n\n",
        );

        for sys in sys_list {
            final_bundle.push_str(&format!("#include {}\n", sys));
        }
        final_bundle.push('\n');
        final_bundle.push_str(&body);

        Ok(final_bundle
            .replace("\n\n\n\n", "\n\n")
            .replace("\n\n\n", "\n\n"))
    }
}
