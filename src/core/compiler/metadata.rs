// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19

//! build metadata parsing and compiler cache sidecar handling.

use super::{BuildArguments, Compiler};
use crate::utils::paths::ProjectLayout;
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// persisted metadata written alongside a compiled `.out` binary in `.argo/<stem>.meta.json`.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct BuildMetadata {
    /// canonicalized (or fallback raw) path to the compiled source file.
    pub source_path: PathBuf,
    /// source file modification timestamp in seconds since `UNIX_EPOCH`.
    pub source_mtime_secs: u64,
    /// compiler command string used to produce the binary.
    pub compiler: String,
    /// C++ standard version (e.g., `20`).
    pub std_version: u32,
    /// optimization mode identifier (empty for debug builds).
    pub mode: String,
    /// whether the binary was built in debug mode.
    pub debug: bool,
    /// whether sanitizers were enabled for the build.
    pub sanitizers: bool,
    /// include directories passed via `-I` during compilation.
    pub include_dirs: Vec<PathBuf>,
}

impl Compiler {
    /// writes `BuildMetadata` JSON for `args` into `.argo/<stem>.meta.json`.
    pub fn write_meta(args: &BuildArguments, sanitizers: bool) -> Result<()> {
        let stem = args.file.file_stem().unwrap_or_default().to_string_lossy();
        let layout = ProjectLayout::from_source(&args.file);
        let meta_path = layout.build_meta(&stem);

        if let Some(parent) = meta_path.parent() {
            let dir_err = || {
                format!(
                    "Failed to create build metadata directory: {}",
                    parent.display()
                )
            };
            fs::create_dir_all(parent).with_context(dir_err)?;
        }

        let source_path = args
            .file
            .canonicalize()
            .unwrap_or_else(|_| args.file.clone());
        let mtime_secs = fs::metadata(&args.file)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs())
            .unwrap_or(0);

        let metadata = BuildMetadata {
            source_path,
            source_mtime_secs: mtime_secs,
            compiler: args.compiler_cmd.clone(),
            std_version: args.std_version,
            mode: args.mode.clone(),
            debug: args.debug,
            sanitizers,
            include_dirs: args.include_dirs.clone(),
        };

        let json_err = "Failed to serialize build metadata";
        let json = serde_json::to_string_pretty(&metadata).context(json_err)?;
        let write_err = || format!("Failed to write build metadata to {}", meta_path.display());
        fs::write(&meta_path, json).with_context(write_err)?;
        Ok(())
    }

    /// reads and deserializes `BuildMetadata` associated with `binary`, returning `None` if missing or invalid.
    pub fn read_meta(binary: &Path) -> Option<BuildMetadata> {
        let stem = binary.file_stem()?.to_string_lossy();
        let layout = ProjectLayout::from_binary(binary);
        let meta_path = layout.build_meta(&stem);
        let contents = fs::read_to_string(meta_path).ok()?;
        serde_json::from_str(&contents).ok()
    }

    /// returns `Some(source_path)` if the source file for `binary` exists and is strictly newer than `binary`.
    pub fn stale_source(binary: &Path) -> Option<PathBuf> {
        let stem = binary.file_stem()?.to_string_lossy();
        let source_path = match Self::read_meta(binary) {
            Some(meta) => meta.source_path,
            None => ProjectLayout::from_binary(binary).source_file(&stem),
        };

        if !source_path.exists() {
            return None;
        }

        let source_meta = fs::metadata(&source_path).ok()?;
        let binary_meta = fs::metadata(binary).ok()?;
        let source_mtime = source_meta.modified().ok()?;
        let binary_mtime = binary_meta.modified().ok()?;

        if source_mtime > binary_mtime {
            Some(source_path)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::temp::TempDir;
    use std::time::Duration;

    /// verifies `write_meta` and `read_meta` round-trip all fields accurately.
    #[test]
    fn meta_roundtrip() {
        let workspace = TempDir::create("meta_roundtrip").expect("create temp workspace");
        let source = workspace.path().join("solution.cpp");
        fs::write(&source, "int main() { return 0; }\n").expect("failed to write source");

        let binary = ProjectLayout::from_source(&source).binary("solution");
        let include_dir = workspace.path().join("include");
        let args = BuildArguments::new()
            .file(&source)
            .includes(std::slice::from_ref(&include_dir))
            .cmd("g++")
            .std(20)
            .debug(true)
            .mode("");

        Compiler::write_meta(&args, true).expect("failed to write build metadata");

        let meta = Compiler::read_meta(&binary).expect("expected readable build metadata");
        let canonical = source.canonicalize().expect("failed to canonicalize");
        assert_eq!(meta.source_path, canonical);
        assert_eq!(meta.compiler, "g++");
        assert_eq!(meta.std_version, 20);
        assert_eq!(meta.mode, "");
        assert!(meta.debug);
        assert!(meta.sanitizers);
        assert_eq!(meta.include_dirs, vec![include_dir]);
        assert!(meta.source_mtime_secs > 0);
    }

    /// verifies `stale_source` detects newer sources, respects fresh binaries, and falls back when metadata is absent.
    #[test]
    fn stale_check() {
        let workspace = TempDir::create("stale_check").expect("create temp workspace");
        let source = workspace.path().join("solve.cpp");
        fs::write(&source, "int main() { return 0; }\n").expect("failed to write source");

        let layout = ProjectLayout::from_source(&source);
        fs::create_dir_all(layout.cache_dir()).expect("failed to create cache dir");
        let binary = layout.binary("solve");
        fs::write(&binary, "binary").expect("failed to write binary");

        let older = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let newer = UNIX_EPOCH + Duration::from_secs(1_700_000_100);

        fs::File::options()
            .write(true)
            .open(&source)
            .expect("open source")
            .set_modified(older)
            .expect("set source mtime");
        fs::File::options()
            .write(true)
            .open(&binary)
            .expect("open binary")
            .set_modified(newer)
            .expect("set binary mtime");

        assert_eq!(Compiler::stale_source(&binary), None);

        fs::File::options()
            .write(true)
            .open(&source)
            .expect("open source")
            .set_modified(newer + Duration::from_secs(10))
            .expect("set newer source mtime");

        assert_eq!(Compiler::stale_source(&binary), Some(source.clone()));

        let args = BuildArguments::new().file(&source).cmd("g++").std(20);
        Compiler::write_meta(&args, false).expect("write build metadata");

        let canonical = source.canonicalize().expect("canonical source");
        assert_eq!(Compiler::stale_source(&binary), Some(canonical));
    }
}
