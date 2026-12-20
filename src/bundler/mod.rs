// author: Walter Linhares
// created: 2026-06-23
// modified: 2026-12-19
//! bundler modules and their public compatibility exports.

/// comment stripping for C and C++ source.
pub mod comment;
/// shared lexical helpers for source processing.
pub mod lexer;
/// local-guard stripping for bundled source.
pub mod local_strip;
/// token-based source minification.
pub mod minify;
/// include parsing and resolution.
pub mod resolver;
/// bundling strategy implementations.
pub mod strategies;

mod constants;
mod options;
mod service;
#[cfg(test)]
mod tests;

pub use constants::{
    BACKSLASH, CARRIAGE_RETURN, DOUBLE_UNDERSCORE, HASH, LINE_BREAK, QUOTE, SINGLE_QUOTE, SLASH,
    STAR, UNDERSCORE,
};
pub use options::{BundleOptions, BundleStrategyKind};
pub use service::Bundler;
