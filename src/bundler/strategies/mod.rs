// author: Walter Linhares
// created: 2026-06-23
// modified: 2026-12-20
//! strategy modules and their public compatibility export.

/// hybrid Clang AST semantic reachability paired with Tree-sitter slicing.
pub mod clang;
/// depth-first topological header inlining.
pub mod topological;
/// tree-based reachability bundling.
pub mod tree_sitter;

mod bundle_strategy;
pub use bundle_strategy::BundleStrategy;
