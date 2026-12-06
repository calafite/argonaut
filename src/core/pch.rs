use crate::core::compiler::{BuildArguments, Compiler};
use crate::utils::paths::PathUtilities;
use crate::utils::ui::Ui;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Initial 64-bit FNV-1a offset basis constant.
const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;

/// 64-bit FNV-1a prime multiplier constant.
const FNV_PRIME: u64 = 0x100000001b3;

/// Wrapper header content precompiled for `<bits/stdc++.h>`.
const WRAPPER_HEADER_CONTENTS: &str = "#include <bits/stdc++.h>\n";

/// Monotonic counter used to generate collision-free temporary PCH filenames.
static NEXT_PCH_TMP_ID: AtomicU64 = AtomicU64::new(0);

/// Service for detecting `<bits/stdc++.h>` usage and managing precompiled header caches.
pub struct PchManager;

impl PchManager {
    /// Returns `true` if any line in `file` contains an `#include <bits/stdc++.h>` directive.
    pub fn uses_bits_stdc(file: &Path) -> bool {
        let contents = match fs::read_to_string(file) {
            Ok(contents) => contents,
            Err(_) => return false,
        };

        contents.lines().any(Self::line_includes_bits_stdc)
    }

    /// Executes `<compiler> --version` and returns its trimmed first line, falling back to `compiler_cmd`.
    pub fn compiler_version_line(compiler_cmd: &str) -> String {
        let mut command = match Compiler::compiler_command(compiler_cmd) {
            Ok(command) => command,
            Err(_) => return compiler_cmd.to_string(),
        };
        command.arg("--version");

        let output = match command.output() {
            Ok(output) => output,
            Err(_) => return compiler_cmd.to_string(),
        };

        if !output.status.success() {
            return compiler_cmd.to_string();
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        match stdout
            .lines()
            .next()
            .map(str::trim)
            .filter(|line| !line.is_empty())
        {
            Some(first_line) => first_line.to_string(),
            None => compiler_cmd.to_string(),
        }
    }

    /// Computes a deterministic 64-bit FNV-1a hexadecimal cache key for a compiler and flag configuration.
    pub fn cache_key(
        compiler_cmd: &str,
        compiler_version: &str,
        std_version: u32,
        mode: &str,
        debug: bool,
        sanitizers: bool,
    ) -> String {
        let mut hash = FNV_OFFSET_BASIS;
        let std_string = std_version.to_string();

        Self::fnv1a_field(&mut hash, compiler_cmd.as_bytes());
        Self::fnv1a_field(&mut hash, compiler_version.as_bytes());
        Self::fnv1a_field(&mut hash, std_string.as_bytes());
        Self::fnv1a_field(&mut hash, mode.as_bytes());
        Self::fnv1a_field(&mut hash, &[u8::from(debug)]);
        Self::fnv1a_field(&mut hash, &[u8::from(sanitizers)]);

        for flag in Compiler::WARNING_FLAGS {
            Self::fnv1a_field(&mut hash, flag.as_bytes());
        }

        format!("{hash:016x}")
    }

    /// Ensures a precompiled `<bits/stdc++.h>` artifact exists for `args` and returns compiler flags to use it.
    pub fn prepare(
        args: &BuildArguments,
        sanitizers: bool,
        cache_root: Option<&Path>,
    ) -> Option<Vec<String>> {
        let root = Self::resolve_cache_root(cache_root)?;
        let compiler_version = Self::compiler_version_line(&args.compiler_cmd);
        let key = Self::cache_key(
            &args.compiler_cmd,
            &compiler_version,
            args.std_version,
            &args.mode,
            args.debug,
            sanitizers,
        );

        let dir = root.join("pch").join(&key);
        if let Err(err) = fs::create_dir_all(&dir) {
            Ui::warn(format!(
                "Failed to create PCH cache directory {}: {err}",
                dir.display()
            ));
            return None;
        }

        let wrapper_header = Self::ensure_wrapper_header(&dir)?;
        if args.compiler_cmd.contains("clang") {
            return Self::prepare_clang(args, &dir, &wrapper_header);
        }

        Self::prepare_gcc(args, &dir, &wrapper_header)
    }

    /// Checks whether a single source line is an `#include <bits/stdc++.h>` preprocessor directive.
    fn line_includes_bits_stdc(line: &str) -> bool {
        let trimmed = line.trim_start();
        if !trimmed.starts_with('#') {
            return false;
        }

        let after_hash = trimmed[1..].trim_start();
        if !after_hash.starts_with("include") {
            return false;
        }

        let after_include = after_hash["include".len()..].trim_start();
        after_include.starts_with("<bits/stdc++.h>")
    }

    /// Feeds `bytes` followed by a field-separator byte into the FNV-1a accumulator `hash`.
    fn fnv1a_field(hash: &mut u64, bytes: &[u8]) {
        Self::fnv1a_update(hash, bytes);
        Self::fnv1a_update(hash, &[0xff]);
    }

    /// Updates `hash` with each byte in `bytes` using the 64-bit FNV-1a step.
    fn fnv1a_update(hash: &mut u64, bytes: &[u8]) {
        for &byte in bytes {
            *hash ^= u64::from(byte);
            *hash = hash.wrapping_mul(FNV_PRIME);
        }
    }

    /// Resolves the PCH cache root from `cache_root` or the platform user cache directory.
    fn resolve_cache_root(cache_root: Option<&Path>) -> Option<PathBuf> {
        match cache_root {
            Some(path) => Some(path.to_path_buf()),
            None => PathUtilities::project_dirs().map(|dirs| dirs.cache_dir().to_path_buf()),
        }
    }

    /// Ensures `<dir>/argo_bits.hpp` exists with `#include <bits/stdc++.h>\n` and returns its path.
    fn ensure_wrapper_header(dir: &Path) -> Option<PathBuf> {
        let wrapper_header = dir.join("argo_bits.hpp");
        if wrapper_header.is_file() {
            return Some(wrapper_header);
        }

        if let Err(err) = fs::write(&wrapper_header, WRAPPER_HEADER_CONTENTS) {
            Ui::warn(format!(
                "Failed to write PCH wrapper header {}: {err}",
                wrapper_header.display()
            ));
            return None;
        }

        Some(wrapper_header)
    }

    /// Builds or reuses a Clang `.pch` file under `dir` and returns `-include-pch <path>`.
    fn prepare_clang(
        args: &BuildArguments,
        dir: &Path,
        wrapper_header: &Path,
    ) -> Option<Vec<String>> {
        let target = dir.join("stdc++.h.pch");
        if !target.is_file() {
            let tmp = Self::temp_pch_path(dir, "stdc++.h.pch");
            if !Self::build_pch_artifact(args, wrapper_header, &tmp, &target) {
                return None;
            }
        }

        Some(vec![
            "-include-pch".to_string(),
            target.to_string_lossy().into_owned(),
        ])
    }

    /// Builds or reuses a GCC `bits/stdc++.h.gch` file under `dir` and returns `-I <dir>`.
    fn prepare_gcc(
        args: &BuildArguments,
        dir: &Path,
        wrapper_header: &Path,
    ) -> Option<Vec<String>> {
        let bits_dir = dir.join("bits");
        if let Err(err) = fs::create_dir_all(&bits_dir) {
            Ui::warn(format!(
                "Failed to create GCC PCH subdirectory {}: {err}",
                bits_dir.display()
            ));
            return None;
        }

        let target = bits_dir.join("stdc++.h.gch");
        if !target.is_file() {
            let tmp = Self::temp_pch_path(&bits_dir, "stdc++.h.gch");
            if !Self::build_pch_artifact(args, wrapper_header, &tmp, &target) {
                return None;
            }
        }

        Some(vec!["-I".to_string(), dir.to_string_lossy().into_owned()])
    }

    /// Generates a unique temporary file path in `dir` for atomic PCH compilation.
    fn temp_pch_path(dir: &Path, artifact_name: &str) -> PathBuf {
        let seq = NEXT_PCH_TMP_ID.fetch_add(1, Ordering::Relaxed);
        dir.join(format!("{artifact_name}.tmp.{}.{seq}", std::process::id()))
    }

    /// Compiles `wrapper_header` into `tmp` using matching build flags and atomically renames it to `target`.
    fn build_pch_artifact(
        args: &BuildArguments,
        wrapper_header: &Path,
        tmp: &Path,
        target: &Path,
    ) -> bool {
        let mut command = match Compiler::compiler_command(&args.compiler_cmd) {
            Ok(command) => command,
            Err(err) => {
                Ui::warn(format!(
                    "Failed to initialize PCH compiler '{}': {err}; falling back to standard compilation.",
                    args.compiler_cmd
                ));
                return false;
            }
        };

        Compiler::apply_build_flags(
            &mut command,
            args.std_version,
            &args.mode,
            args.debug,
            &args.compiler_cmd,
            false,
            false,
        );
        command
            .arg("-x")
            .arg("c++-header")
            .arg(wrapper_header)
            .arg("-o")
            .arg(tmp);

        let output = match command.output() {
            Ok(output) => output,
            Err(err) => {
                let _ = fs::remove_file(tmp);
                Ui::warn(format!(
                    "Failed to run PCH compilation with '{}': {err}; falling back to standard compilation.",
                    args.compiler_cmd
                ));
                return false;
            }
        };

        if !output.status.success() {
            let _ = fs::remove_file(tmp);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = stderr
                .lines()
                .next()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .unwrap_or("compiler returned non-zero exit status");
            Ui::warn(format!(
                "Failed to build precompiled header ({detail}); falling back to standard compilation."
            ));
            return false;
        }

        if let Err(err) = fs::rename(tmp, target) {
            let _ = fs::remove_file(tmp);
            Ui::warn(format!(
                "Failed to finalize precompiled header {}: {err}; falling back to standard compilation.",
                target.display()
            ));
            return false;
        }

        true
    }
}
