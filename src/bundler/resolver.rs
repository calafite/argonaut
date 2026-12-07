use std::path::{Path, PathBuf};

/// Parsed C++ `#include` directive target and delimiter style.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Include {
    /// Header path extracted from between `"..."` or `<...>`.
    pub path: String,
    /// `true` for quoted `#include "path"` directives, `false` for angled `#include <path>`.
    pub is_quote: bool,
}

/// Resolves `#include` directives against the current file directory and configured search paths.
pub struct Resolver {
    /// Ordered list of `-I` and configured library include directories.
    include_dirs: Vec<PathBuf>,
}

impl Resolver {
    /// Creates a new [`Resolver`] searching `include_dirs` in order.
    pub fn new(include_dirs: Vec<PathBuf>) -> Self {
        Self { include_dirs }
    }

    /// Resolves `include` relative to `current_file` (when quoted) and then `self.include_dirs`.
    pub fn resolve(&self, include: &Include, current_file: &Path) -> Option<PathBuf> {
        let local_parent = if include.is_quote {
            current_file.parent()
        } else {
            None
        };
        if let Some(found) = local_parent.and_then(|dir| Self::find_file(dir, &include.path)) {
            return Some(found);
        }

        self.include_dirs
            .iter()
            .find_map(|dir| Self::find_file(dir, &include.path))
    }

    /// Searches `dir` for `target` and returns its canonical path if it exists.
    fn find_file(dir: &Path, target: &str) -> Option<PathBuf> {
        let candidate = dir.join(target);
        if candidate.exists() {
            return Some(Self::canonicalize(candidate));
        }
        None
    }

    /// Returns the canonical path when available, falling back to the original path.
    fn canonicalize(path: PathBuf) -> PathBuf {
        path.canonicalize().unwrap_or(path)
    }
}

/// Parses a single source line into an [`Include`] if it is a valid `#include` directive.
pub fn parse_include(line: &str) -> Option<Include> {
    let target = strip_include(line)?;
    extract_include(target)
}

/// Strips a leading `#include` prefix and returns the remainder of the line.
fn strip_include(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    let after_hash = trimmed.strip_prefix("#")?.trim_start();
    let target = after_hash.strip_prefix("include")?.trim();
    Some(target)
}

/// Extracts the path and delimiter style from the argument portion of an `#include` line.
fn extract_include(target: &str) -> Option<Include> {
    let quote_rest = target.strip_prefix('"');
    if let Some(rest) = quote_rest {
        let end_index = rest.find('"')?;
        return Some(Include {
            path: rest[..end_index].to_string(),
            is_quote: true,
        });
    }

    let angle_rest = target.strip_prefix('<');
    if let Some(rest) = angle_rest {
        let end_index = rest.find('>')?;
        return Some(Include {
            path: rest[..end_index].to_string(),
            is_quote: false,
        });
    }

    None
}
