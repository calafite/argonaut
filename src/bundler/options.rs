// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19
//! public options and strategy selection for bundling.

use std::path::PathBuf;

/// header bundling strategy selectable from the CLI or API.
#[derive(clap::ValueEnum, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BundleStrategyKind {
    /// Tree-sitter AST parsing with reachability-based dead-code elimination.
    #[default]
    TreeSitter,

    /// depth-first topological header inlining without AST dead-code elimination.
    #[value(help = "Depth-first topological header inlining without AST dead-code elimination")]
    Topological,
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

    /// header bundling strategy (treesitter or topological).
    pub strategy: BundleStrategyKind,

    /// whether to validate the bundle with the configured compiler before writing output.
    pub verify: bool,

    /// whether to remove local-only debug sections from bundled output.
    pub strip_local: bool,

    /// whether to copy the final bundled source code to the system clipboard.
    pub copy: bool,
}
