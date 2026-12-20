// author: Walter Linhares
// created: 2026-06-23
// modified: 2026-12-20

use super::BundleStrategy;
use crate::bundler::comment::strip_comments;
use crate::bundler::hygiene::BundleHygiene;
use crate::bundler::local_strip::LocalStripper;
use crate::bundler::resolver::{Resolver, parse_include};
use anyhow::{Context, Result, bail};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// bundles C++ sources by inlining dependencies in depth-first post-order.
/// while deduplicating visited files and hoisting system headers.
pub struct TopologicalInliner {
    /// canonical paths of headers whose contents have already been emitted.
    emitted: HashSet<PathBuf>,

    /// active recursion stack used to detect circular dependencies.
    call_stack: HashSet<PathBuf>,

    /// unresolved system targets collected for the bundle header.
    system_includes: HashSet<String>,

    /// whether `#ifdef LOCAL` / `#ifndef LOCAL` blocks are stripped before parsing.
    strip_local: bool,
}

/// supplies an empty starting state for dependency inlining.
impl Default for TopologicalInliner {
    /// creates a fresh inliner with no visited headers.
    fn default() -> Self {
        Self::new()
    }
}

impl TopologicalInliner {
    /// creates an empty topological inliner state.
    pub fn new() -> Self {
        Self::with_strip(false)
    }

    /// creates an empty topological inliner state configured with pre-parse local stripping.
    pub fn with_strip(strip_local: bool) -> Self {
        Self {
            emitted: HashSet::new(),
            call_stack: HashSet::new(),
            system_includes: HashSet::new(),
            strip_local,
        }
    }

    /// recursively visits file, detects cycles, and appends non-include lines to output.
    fn dfs(&mut self, file: &Path, resolver: &Resolver, output: &mut String) -> Result<()> {
        let full_path = file.canonicalize().unwrap_or_else(|_| file.to_path_buf());
        if self.emitted.contains(&full_path) {
            return Ok(());
        }

        if !self.call_stack.insert(full_path.clone()) {
            bail!(
                "Circular #include dependency detected involving: {}",
                full_path.display()
            );
        }

        let read_err = || format!("Failed to read source: {}", full_path.display());

        let raw_content = fs::read_to_string(&full_path).with_context(read_err)?;
        let source_content = if self.strip_local {
            LocalStripper::strip_local(&raw_content)
        } else {
            raw_content
        };

        let clean_content = strip_comments(&source_content);
        for (raw_line, clean_line) in source_content.lines().zip(clean_content.lines()) {
            self.process_line(raw_line, clean_line, &full_path, resolver, output)?;
        }
        self.call_stack.remove(&full_path);
        self.emitted.insert(full_path);
        Ok(())
    }

    /// processes a single line, recursively inlining resolved headers or recording system includes.
    fn process_line(
        &mut self,
        raw_line: &str,
        clean_line: &str,
        current_file: &Path,
        resolver: &Resolver,
        output: &mut String,
    ) -> Result<()> {
        let trimmed = clean_line.trim();
        if trimmed.starts_with("#pragma once") {
            return Ok(());
        }

        if let Some(include) = parse_include(trimmed) {
            if let Some(resolved) = resolver.resolve(&include, current_file) {
                self.dfs(&resolved, resolver, output)?;
            } else {
                let formatted = Self::format_include(&include.path, include.is_quote);
                self.system_includes.insert(formatted);
            }

            return Ok(());
        }

        output.push_str(raw_line);
        output.push('\n');
        Ok(())
    }

    /// restores the delimiter style around an unresolved include target.
    fn format_include(path: &str, is_quote: bool) -> String {
        if is_quote {
            format!("\"{path}\"")
        } else {
            format!("<{path}>")
        }
    }
}

impl BundleStrategy for TopologicalInliner {
    /// inlines all local headers reachable from entry and emits hoisted system headers first.
    fn bundle(&mut self, entry: &Path, resolver: &Resolver) -> Result<String> {
        let mut body = String::new();
        self.dfs(entry, resolver, &mut body)?;

        let mut system_list: Vec<_> = self.system_includes.iter().cloned().collect();
        system_list.sort();

        let mut bundle_text = String::new();
        bundle_text
            .push_str("// ====================================================================\n");
        bundle_text.push_str("// Bundled by Argonaut\n");
        bundle_text.push_str(
            "// ====================================================================\n\n",
        );
        for header in system_list {
            bundle_text.push_str(&format!("#include {}\n", header));
        }
        bundle_text.push('\n');
        bundle_text.push_str(&body);
        Ok(BundleHygiene::collapse_blanks(&bundle_text))
    }
}
