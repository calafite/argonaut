// author: Walter Linhares
// created: 2026-06-23
// modified: 2026-12-19
//! strategy modules and their public compatibility export.

/// depth-first topological header inlining.
pub mod topological;
/// tree-based reachability bundling.
pub mod tree_sitter;

mod bundle_strategy;
pub use bundle_strategy::BundleStrategy;
