// author: Walter Linhares
// created: 2026-06-23
// modified: 2026-12-20

use std::path::{Path, PathBuf};

/// parsed C++ include target and delimiter style.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Include {
    /// header path extracted from a quoted or angled include target.
    pub path: String,

    /// whether the target used quoted rather than angled include delimiters.
    pub is_quote: bool,
}

/// resolves local includes against the current directory and configured search paths.
pub struct Resolver {
    /// ordered list of command-line and configured include directories.
    include_dirs: Vec<PathBuf>,
}

impl Resolver {
    /// creates a resolver that searches configured include directories in priority order.
    pub fn new(include_dirs: Vec<PathBuf>) -> Self {
        Self { include_dirs }
    }

    /// returns the configured include search directories in priority order.
    pub fn include_dirs(&self) -> &[PathBuf] {
        &self.include_dirs
    }

    /// searches the current directory for quoted targets, then checks configured include paths.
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

    /// searches dir for target and returns its canonical path if it exists.
    fn find_file(dir: &Path, target: &str) -> Option<PathBuf> {
        let candidate = dir.join(target);
        if candidate.exists() {
            return Some(Self::canonicalize(candidate));
        }
        None
    }

    /// returns the canonical path when available, falling back to the original path.
    fn canonicalize(path: PathBuf) -> PathBuf {
        path.canonicalize().unwrap_or(path)
    }
}

/// parses a source line when it contains a valid include directive.
pub fn parse_include(line: &str) -> Option<Include> {
    let target = strip_include(line)?;
    extract_include(target)
}

/// removes the include keyword and returns the remaining directive text.
fn strip_include(line: &str) -> Option<&str> {
    let trimmed = line.trim();

    let after_hash = trimmed.strip_prefix("#")?.trim_start();

    let target = after_hash.strip_prefix("include")?.trim();
    Some(target)
}

/// extracts the target path and delimiter style from an include directive.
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
