// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19
//! build metadata and configuration context for profiler runs.

use crate::config::settings::Configuration;
use crate::core::compiler::{BuildMetadata, Compiler};
use crate::utils::paths::PathUtilities;
use std::path::Path;

/// build configuration context forwarded to the Python profiling engine.
pub(super) struct BuildContext {
    /// C++ standard version (e.g., `20`).
    pub(super) std_version: u32,
    /// optimization mode identifier (`o3`, `ofast`, or empty for default `-O2`).
    pub(super) mode: String,
    /// include search paths forwarded as compiler `-I` flags.
    pub(super) include_dirs: Vec<String>,
}

impl Default for BuildContext {
    /// returns default C++20 release build context with no extra include directories.
    fn default() -> Self {
        Self {
            std_version: 20,
            mode: String::new(),
            include_dirs: Vec::new(),
        }
    }
}

impl BuildContext {
    /// resolves C++ standard, optimization mode, and include paths from build metadata or config fallbacks.
    pub(super) fn resolve(
        meta: Option<&BuildMetadata>,
        config: &Configuration,
        source: Option<&Path>,
    ) -> Self {
        if let Some(build_meta) = meta {
            let include_dirs = build_meta
                .include_dirs
                .iter()
                .map(|dir| dir.to_string_lossy().into_owned())
                .collect();
            return Self {
                std_version: build_meta.std_version,
                mode: build_meta.mode.clone(),
                include_dirs,
            };
        }

        let include_dirs = match source {
            Some(src) => PathUtilities::include_dirs(&[], config, src)
                .into_iter()
                .map(|dir| dir.to_string_lossy().into_owned())
                .collect(),
            None => config
                .build
                .include_dirs
                .iter()
                .map(|dir| {
                    PathUtilities::expand_path(dir)
                        .to_string_lossy()
                        .into_owned()
                })
                .collect(),
        };

        Self {
            std_version: config.build.std,
            mode: String::new(),
            include_dirs,
        }
    }

    /// resolves build context directly from `binary` metadata, falling back to C++20 defaults.
    pub(super) fn from_binary(binary: &Path) -> Self {
        match Compiler::read_meta(binary) {
            Some(build_meta) => Self {
                std_version: build_meta.std_version,
                mode: build_meta.mode,
                include_dirs: build_meta
                    .include_dirs
                    .into_iter()
                    .map(|dir| dir.to_string_lossy().into_owned())
                    .collect(),
            },
            None => Self::default(),
        }
    }
}
