// author: Walter Linhares
// created: 2026-12-20
// modified: 2026-12-20
//! Level 2 hybrid Clang semantic bundling strategy paired with Tree-sitter source slicing.

use super::BundleStrategy;
use super::tree_sitter::TreeSitterShaker;
use crate::bundler::options::ShakeOptions;
use crate::bundler::resolver::Resolver;
use crate::config::settings::Configuration;
use crate::utils::process::ProcessUtil;
use crate::utils::temp::TempDir;
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use ast_json::DeclGraph;
use mapper::{ClangMapper, MapInput};
use pch::ClangPch;
use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Output;

/// Clang JSON AST parser and reachability graph.
pub mod ast_json;
/// maps surviving Clang declaration spans back onto Tree-sitter source blocks.
pub(crate) mod mapper;
/// cached Clang precompiled header builder for `<bits/stdc++.h>`.
pub mod pch;

/// configuration parameters controlling the Level 2 Clang AST strategy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClangConfig {
    /// clang compiler binary or command string.
    pub compiler: String,

    /// target C++ language standard year (e.g. `17`, `20`, `23`).
    pub std_version: u32,

    /// optional override directory for cached Clang AST precompiled headers.
    pub cache_dir: Option<PathBuf>,
}

impl Default for ClangConfig {
    /// creates default Clang configuration targeting `clang++` and C++20.
    fn default() -> Self {
        Self {
            compiler: String::from("clang++"),
            std_version: 20,
            cache_dir: None,
        }
    }
}

/// workspace paths and optional RAII mirror directory passed to Clang.
struct MirrorState {
    /// temporary mirror directory kept alive until Clang finishes parsing.
    _temp_dir: Option<TempDir>,

    /// entry translation unit path passed to Clang.
    entry_path: PathBuf,

    /// include directories passed via `-I` to Clang.
    include_dirs: Vec<PathBuf>,

    /// maps mirrored canonical paths back to original canonical file paths.
    path_map: HashMap<PathBuf, PathBuf>,
}

/// bundles C++ translation units using Clang AST semantic reachability and Tree-sitter slicing.
pub struct ClangShaker {
    /// dead-code elimination scope flags shared with Level 1.
    options: ShakeOptions,

    /// Clang compiler binary, standard target, and PCH cache override settings.
    config: ClangConfig,
}

impl Default for ClangShaker {
    /// creates a fresh Clang shaker with default shake and compiler options.
    fn default() -> Self {
        Self::new()
    }
}

impl ClangShaker {
    /// creates a Clang shaker with default shake options and `ClangConfig::default()`.
    pub fn new() -> Self {
        Self::with_options(ShakeOptions::default(), ClangConfig::default())
    }

    /// creates a Clang shaker with explicit `options` and `config`.
    pub fn with_options(options: ShakeOptions, config: ClangConfig) -> Self {
        Self { options, config }
    }

    /// resolves the Clang compiler command from `[bundle].clang_compiler`, `[build].compiler`,
    /// or `"clang++"`.
    pub fn resolve_compiler(config: &Configuration) -> String {
        if let Some(custom) = &config.bundle.clang_compiler {
            let trimmed = custom.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        if config.build.compiler.contains("clang") {
            return config.build.compiler.clone();
        }
        String::from("clang++")
    }

    /// returns `true` when the executable token of `compiler` resolves on `PATH` or filesystem.
    pub fn is_available(compiler: &str) -> bool {
        let binary = match compiler.split_whitespace().next() {
            Some(token) => token,
            None => return false,
        };
        ProcessUtil::find_binary(binary).is_some()
    }

    /// prepares a direct or stripped-mirror workspace for Clang invocation.
    fn build_mirror(
        file_buffers: &HashMap<PathBuf, Vec<u8>>,
        entry_path: &Path,
        include_dirs: &[PathBuf],
        any_stripped: bool,
    ) -> Result<MirrorState> {
        if !any_stripped {
            return Ok(MirrorState {
                _temp_dir: None,
                entry_path: entry_path.to_path_buf(),
                include_dirs: include_dirs.to_vec(),
                path_map: HashMap::new(),
            });
        }

        let common_root = Self::common_root(file_buffers, include_dirs);
        let temp_dir = TempDir::create("clang-mirror")?;
        let mut path_map = HashMap::new();
        let mut mirror_entry = entry_path.to_path_buf();

        for (orig_path, bytes) in file_buffers {
            let rel_path = Self::relative_to(orig_path, &common_root);
            let mirror_path = temp_dir.path().join(&rel_path);
            if let Some(parent) = mirror_path.parent() {
                let dir_err = || format!("Failed to create mirror directory: {}", parent.display());
                fs::create_dir_all(parent).with_context(dir_err)?;
            }
            let write_err =
                || format!("Failed to write mirrored source: {}", mirror_path.display());
            fs::write(&mirror_path, bytes).with_context(write_err)?;

            let mirror_canon = mirror_path
                .canonicalize()
                .unwrap_or_else(|_| mirror_path.clone());
            path_map.insert(mirror_canon.clone(), orig_path.clone());
            path_map.insert(mirror_path.clone(), orig_path.clone());

            if orig_path == entry_path {
                mirror_entry = mirror_canon;
            }
        }

        let mut mirror_includes = Vec::new();
        for dir in include_dirs {
            let canon_dir = dir.canonicalize().unwrap_or_else(|_| dir.clone());
            if canon_dir.starts_with(&common_root) {
                let rel_dir = Self::relative_to(&canon_dir, &common_root);
                let candidate = temp_dir.path().join(rel_dir);
                if candidate.is_dir() {
                    mirror_includes.push(candidate);
                }
            }
            mirror_includes.push(canon_dir);
        }

        Ok(MirrorState {
            _temp_dir: Some(temp_dir),
            entry_path: mirror_entry,
            include_dirs: mirror_includes,
            path_map,
        })
    }

    /// finds the longest component-wise common prefix shared by local files and ancestor include
    /// directories.
    fn common_root(file_buffers: &HashMap<PathBuf, Vec<u8>>, include_dirs: &[PathBuf]) -> PathBuf {
        let mut paths: Vec<PathBuf> = file_buffers.keys().cloned().collect();
        for dir in include_dirs {
            let canon_dir = dir.canonicalize().unwrap_or_else(|_| dir.clone());
            if file_buffers.keys().any(|file| file.starts_with(&canon_dir)) {
                paths.push(canon_dir);
            }
        }

        let first = match paths.first() {
            Some(path) => path.clone(),
            None => return PathBuf::new(),
        };
        let mut prefix: Vec<Component<'_>> = first.components().collect();
        for path in &paths[1..] {
            let mut matched = 0usize;
            for (left, right) in prefix.iter().zip(path.components()) {
                if *left == right {
                    matched += 1;
                } else {
                    break;
                }
            }
            prefix.truncate(matched);
        }

        let mut root = PathBuf::new();
        for comp in prefix {
            root.push(comp.as_os_str());
        }
        root
    }

    /// strips `root` prefix from `path`, falling back to normal path components.
    fn relative_to(path: &Path, root: &Path) -> PathBuf {
        if root.as_os_str().is_empty() {
            return Self::normal_path(path);
        }
        if let Ok(rel) = path.strip_prefix(root) {
            return rel.to_path_buf();
        }
        Self::normal_path(path)
    }

    /// collects normal components of `path` into a relative `PathBuf`.
    fn normal_path(path: &Path) -> PathBuf {
        let mut rel = PathBuf::new();
        for comp in path.components() {
            if let Component::Normal(segment) = comp {
                rel.push(segment);
            }
        }
        rel
    }

    /// runs Clang `-Xclang -ast-dump=json -fsyntax-only` with optional PCH fallback retry.
    fn invoke_clang(
        &self,
        entry_path: &Path,
        include_dirs: &[PathBuf],
        pch_path: Option<&Path>,
    ) -> Result<Vec<u8>> {
        let mut output = Self::run_once(&self.config, entry_path, include_dirs, pch_path)?;
        if pch_path.is_some() && (!output.status.success() || !Self::valid_json(&output.stdout)) {
            Ui::warn("Clang rejected cached PCH; retrying AST dump without -include-pch");
            output = Self::run_once(&self.config, entry_path, include_dirs, None)?;
        }

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = stderr
                .lines()
                .map(str::trim)
                .find(|line| line.contains("error:"))
                .or_else(|| stderr.lines().map(str::trim).find(|line| !line.is_empty()))
                .unwrap_or("compiler returned non-zero exit status");
            anyhow::bail!("Clang AST dump failed: {detail}");
        }

        if !Self::valid_json(&output.stdout) {
            anyhow::bail!("Clang produced empty or malformed JSON AST output");
        }

        Ok(output.stdout)
    }

    /// executes one `clang++ -Xclang -ast-dump=json -fsyntax-only` invocation.
    fn run_once(
        config: &ClangConfig,
        entry_path: &Path,
        include_dirs: &[PathBuf],
        pch_path: Option<&Path>,
    ) -> Result<Output> {
        let mut command = ClangPch::compiler_cmd(&config.compiler)?;
        command.arg(format!("-std=c++{}", config.std_version));
        for dir in include_dirs {
            command.arg("-I").arg(dir);
        }
        if let Some(pch) = pch_path {
            command.arg("-include-pch").arg(pch);
        }
        command
            .arg("-Xclang")
            .arg("-ast-dump=json")
            .arg("-fsyntax-only")
            .arg(entry_path);

        let spawn_err = || format!("Failed to execute Clang compiler '{}'", config.compiler);
        command.output().with_context(spawn_err)
    }

    /// checks whether stdout starts with a JSON object after optional leading whitespace.
    fn valid_json(stdout: &[u8]) -> bool {
        stdout
            .iter()
            .find(|byte| !byte.is_ascii_whitespace())
            .copied()
            == Some(b'{')
    }
}

impl BundleStrategy for ClangShaker {
    /// executes hybrid Clang AST semantic reachability paired with Tree-sitter source slicing.
    fn bundle(&mut self, entry: &Path, resolver: &Resolver) -> Result<String> {
        if !Self::is_available(&self.config.compiler) {
            anyhow::bail!(
                "Clang compiler '{}' was not found. Install clang++, pass --strategy tree-sitter, or run `argo doctor`.",
                self.config.compiler
            );
        }

        let unit = TreeSitterShaker::extract_unit(entry, resolver, self.options)?;
        let mirror = Self::build_mirror(
            &unit.file_buffers,
            &unit.entry_path,
            resolver.include_dirs(),
            unit.any_stripped,
        )?;

        let source_texts: Vec<String> = unit
            .file_buffers
            .values()
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
            .collect();
        let source_refs: Vec<&str> = source_texts.iter().map(String::as_str).collect();
        let entry_raw = unit
            .file_buffers
            .get(&unit.entry_path)
            .map(|bytes| String::from_utf8_lossy(bytes))
            .unwrap_or_default();

        let pch_path =
            if ClangPch::detect_bits(&source_refs) && !ClangPch::has_predefine(&entry_raw) {
                ClangPch::prepare_bits(
                    &self.config.compiler,
                    self.config.std_version,
                    self.config.cache_dir.as_deref(),
                )
            } else {
                None
            };

        let json_bytes = self.invoke_clang(
            &mirror.entry_path,
            &mirror.include_dirs,
            pch_path.as_deref(),
        )?;
        let graph = DeclGraph::parse_mapped(
            &json_bytes,
            &unit.local_files,
            &unit.entry_path,
            &mirror.path_map,
            self.options.keep_entry,
        )?;
        let live_ids = graph.reachable();
        let (top_spans, member_spans) = graph.surviving_spans(&live_ids);

        let output = ClangMapper::assemble(MapInput {
            unit: &unit,
            top_spans: &top_spans,
            member_spans: &member_spans,
            options: self.options,
        });
        Ok(output)
    }
}
