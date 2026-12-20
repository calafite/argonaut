// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19
//! common interface for header bundling strategies.

use crate::bundler::resolver::Resolver;
use anyhow::Result;
use std::path::Path;

/// common interface implemented by C++ header bundling strategies.
pub trait BundleStrategy {
    /// bundles entry and its transitive local headers resolved via resolver into a single
    /// C++ translation unit.
    fn bundle(&mut self, entry: &Path, resolver: &Resolver) -> Result<String>;
}
