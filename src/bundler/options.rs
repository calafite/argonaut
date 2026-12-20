// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-20
//! public options and strategy selection for bundling.

use std::path::PathBuf;

/// header bundling strategy selectable from the CLI or API.
#[derive(
    clap::ValueEnum,
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum BundleStrategyKind {
    /// Tree-sitter AST parsing with reachability-based dead-code elimination.
    #[default]
    TreeSitter,

    /// hybrid Clang AST semantic reachability with Tree-sitter source slicing.
    #[value(help = "Hybrid Clang AST semantic reachability with Tree-sitter source slicing")]
    Clang,

    /// depth-first topological header inlining without AST dead-code elimination.
    #[value(help = "Depth-first topological header inlining without AST dead-code elimination")]
    Topological,

    /// Clang semantic strategy when available, falling back to Tree-sitter.
    #[value(help = "Use Clang semantic strategy when available, falling back to Tree-sitter")]
    Auto,
}

/// minification profile selectable from the CLI or configuration.
#[derive(
    clap::ValueEnum,
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum MinifyLevel {
    /// token-level macro aliasing and directive compaction preserving AST structure.
    #[default]
    Standard,

    /// adds scope-safe AST alpha-renaming, phrase aliasing, and micro-cleanups.
    Aggressive,
}

/// dead-code elimination scope flags passed to bundling strategies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShakeOptions {
    /// whether to strip `#ifdef LOCAL` / `#ifndef LOCAL` blocks before parsing.
    pub strip_local: bool,

    /// whether to preserve all entry-file top-level declarations without shaking.
    pub keep_entry: bool,

    /// whether to preserve all methods inside retained structs and classes.
    pub keep_methods: bool,

    /// whether to omit redundant standard headers when `<bits/stdc++.h>` survives.
    pub dedup_includes: bool,
}

impl Default for ShakeOptions {
    /// creates default shaking options with include deduplication enabled.
    fn default() -> Self {
        Self {
            strip_local: false,
            keep_entry: false,
            keep_methods: false,
            dedup_includes: true,
        }
    }
}

/// options controlling source minification profile and C++ standard target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MinifyOptions {
    /// compression profile (`standard` or `aggressive`).
    pub level: MinifyLevel,

    /// target C++ standard year (e.g. `17`, `20`, `23`).
    pub std_version: u32,
}

impl Default for MinifyOptions {
    /// creates default minification options targeting standard C++20 compression.
    fn default() -> Self {
        Self {
            level: MinifyLevel::Standard,
            std_version: 20,
        }
    }
}

/// options customizing header bundling, local-guard stripping, minification, verification, and
/// clipboard copy.
#[derive(Debug, Clone, Default)]
pub struct BundleOptions {
    /// optional custom destination path for the bundled output file.
    pub out: Option<PathBuf>,

    /// additional include directories provided via CLI flags.
    pub include_dirs: Vec<String>,

    /// whether to minify identifiers and macros after bundling.
    pub minify: bool,

    /// header bundling strategy (`tree-sitter`, `clang`, `topological`, or `auto`).
    pub strategy: BundleStrategyKind,

    /// whether to validate the bundle with the configured compiler before writing output.
    pub verify: bool,

    /// whether to remove local-only debug sections before parsing and bundling.
    pub strip_local: bool,

    /// whether to copy the final bundled source code to the system clipboard.
    pub copy: bool,

    /// whether to preserve all entry-file top-level declarations without shaking.
    pub keep_entry: bool,

    /// whether to preserve all methods inside retained structs and classes.
    pub keep_methods: bool,

    /// whether to retain standard C++ headers even when `<bits/stdc++.h>` is present.
    pub no_dedup_includes: bool,

    /// optional override for the minification profile.
    pub minify_level: Option<MinifyLevel>,

    /// whether to fall back to `tree-sitter` if `clang++` is unavailable.
    pub fallback: bool,
}

impl BundleOptions {
    /// derives dead-code elimination flags from these bundle options.
    pub fn shake_options(&self) -> ShakeOptions {
        ShakeOptions {
            strip_local: self.strip_local,
            keep_entry: self.keep_entry,
            keep_methods: self.keep_methods,
            dedup_includes: !self.no_dedup_includes,
        }
    }
}
