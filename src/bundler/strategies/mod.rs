use crate::bundler::resolver::Resolver;
use anyhow::Result;
use std::path::Path;

/// Depth-first topological header inlining strategy without AST dead-code elimination.
pub mod topological;
/// Tree-sitter AST-based header bundling and dead-code elimination strategy.
pub mod tree_sitter;

/// Common interface implemented by C++ header bundling strategies.
pub trait BundleStrategy {
    /// Bundles `entry` and its transitive local headers resolved via `resolver` into a single
    /// C++ translation unit.
    fn bundle(&mut self, entry: &Path, resolver: &Resolver) -> Result<String>;
}
