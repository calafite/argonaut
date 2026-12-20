// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19

use crate::core::compiler::{BuildArguments, Compiler};
use crate::utils::paths::PathUtilities;
use crate::utils::temp::TempGuard;
use crate::utils::ui::Ui;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// initial 64-bit FNV-1a offset basis constant.
const FNV_OFFSET: u64 = 0xcbf29ce484222325;

/// 64-bit FNV-1a prime multiplier constant.
const FNV_PRIME: u64 = 0x100000001b3;

/// wrapper header content precompiled for `<bits/stdc++.h>`.
const WRAPPER_HEADER: &str = "#include <bits/stdc++.h>\n";

/// monotonic counter used to generate collision-free temporary pch filenames.
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// service for detecting `<bits/stdc++.h>` usage and managing precompiled header caches.
pub struct PchManager;

impl PchManager {
    /// returns `true` if any line in `file` contains an `#include <bits/stdc++.h>` directive.
    pub fn uses_bits(file: &Path) -> bool {
        let contents = match fs::read_to_string(file) {
            Ok(contents) => contents,
            Err(_) => return false,
        };

        contents.lines().any(Self::has_bits)
    }

    /// executes `<compiler> --version` and returns its trimmed first line, falling back to `compiler_cmd`.
    pub fn compiler_ver(compiler_cmd: &str) -> String {
        let mut command = match Compiler::compiler_cmd(compiler_cmd) {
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

    /// computes a deterministic 64-bit FNV-1a hexadecimal cache key for a compiler and flag configuration.
    pub fn cache_key(
        compiler_cmd: &str,
        compiler_ver: &str,
        std_version: u32,
        mode: &str,
        debug: bool,
        sanitizers: bool,
    ) -> String {
        let mut hash = FNV_OFFSET;
        let std_text = std_version.to_string();

        Self::fnv_field(&mut hash, compiler_cmd.as_bytes());
        Self::fnv_field(&mut hash, compiler_ver.as_bytes());
        Self::fnv_field(&mut hash, std_text.as_bytes());
        Self::fnv_field(&mut hash, mode.as_bytes());
        Self::fnv_field(&mut hash, &[u8::from(debug)]);
        Self::fnv_field(&mut hash, &[u8::from(sanitizers)]);

        for flag in Compiler::WARNING_FLAGS {
            Self::fnv_field(&mut hash, flag.as_bytes());
        }

        format!("{hash:016x}")
    }

    /// ensures a precompiled `<bits/stdc++.h>` artifact exists for `args` and returns compiler flags to use it.
    pub fn prepare(
        args: &BuildArguments,
        sanitizers: bool,
        cache_dir: Option<&Path>,
    ) -> Option<Vec<String>> {
        let root = Self::cache_root(cache_dir)?;
        let version = Self::compiler_ver(&args.compiler_cmd);
        let key = Self::cache_key(
            &args.compiler_cmd,
            &version,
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

        let wrapper = Self::wrapper_header(&dir)?;
        if args.compiler_cmd.contains("clang") {
            return Self::prepare_clang(args, &dir, &wrapper);
        }

        Self::prepare_gcc(args, &dir, &wrapper)
    }

    /// checks whether a single source line is an `#include <bits/stdc++.h>` preprocessor directive.
    fn has_bits(line: &str) -> bool {
        let trimmed = line.trim_start();
        if !trimmed.starts_with('#') {
            return false;
        }

        let after_hash = trimmed[1..].trim_start();
        if !after_hash.starts_with("include") {
            return false;
        }

        let after_inc = after_hash["include".len()..].trim_start();
        after_inc.starts_with("<bits/stdc++.h>")
    }

    /// feeds `bytes` followed by a field-separator byte into the FNV-1a accumulator `hash`.
    fn fnv_field(hash: &mut u64, bytes: &[u8]) {
        Self::fnv_bytes(hash, bytes);
        Self::fnv_bytes(hash, &[0xff]);
    }

    /// updates `hash` with each byte in `bytes` using the 64-bit FNV-1a step.
    fn fnv_bytes(hash: &mut u64, bytes: &[u8]) {
        for &byte in bytes {
            *hash ^= u64::from(byte);
            *hash = hash.wrapping_mul(FNV_PRIME);
        }
    }

    /// resolves the pch cache root from `cache_dir` or the platform user cache directory.
    fn cache_root(cache_dir: Option<&Path>) -> Option<PathBuf> {
        match cache_dir {
            Some(path) => Some(path.to_path_buf()),
            None => PathUtilities::project_dirs().map(|dirs| dirs.cache_dir().to_path_buf()),
        }
    }

    /// ensures `<dir>/argo_bits.hpp` exists with `#include <bits/stdc++.h>\n` and returns its path.
    fn wrapper_header(dir: &Path) -> Option<PathBuf> {
        let wrapper = dir.join("argo_bits.hpp");
        if wrapper.is_file() {
            return Some(wrapper);
        }

        if let Err(err) = fs::write(&wrapper, WRAPPER_HEADER) {
            Ui::warn(format!(
                "Failed to write PCH wrapper header {}: {err}",
                wrapper.display()
            ));
            return None;
        }

        Some(wrapper)
    }

    /// builds or reuses a Clang `.pch` file under `dir` and returns `-include-pch <path>`.
    fn prepare_clang(args: &BuildArguments, dir: &Path, wrapper: &Path) -> Option<Vec<String>> {
        let target = dir.join("stdc++.h.pch");
        if !target.is_file() {
            let tmp = Self::temp_path(dir, "stdc++.h.pch");
            if !Self::build_pch(args, wrapper, &tmp, &target) {
                return None;
            }
        }

        Some(vec![
            "-include-pch".to_string(),
            target.to_string_lossy().into_owned(),
        ])
    }

    /// builds or reuses a GCC `bits/stdc++.h.gch` file under `dir` and returns `-I <dir>`.
    fn prepare_gcc(args: &BuildArguments, dir: &Path, wrapper: &Path) -> Option<Vec<String>> {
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
            let tmp = Self::temp_path(&bits_dir, "stdc++.h.gch");
            if !Self::build_pch(args, wrapper, &tmp, &target) {
                return None;
            }
        }

        Some(vec!["-I".to_string(), dir.to_string_lossy().into_owned()])
    }

    /// generates a unique temporary file path in `dir` for atomic pch compilation.
    fn temp_path(dir: &Path, name: &str) -> PathBuf {
        let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        dir.join(format!("{name}.tmp.{}.{seq}", std::process::id()))
    }

    /// compiles `wrapper` into `tmp` using matching build flags and atomically renames it to `target`.
    fn build_pch(args: &BuildArguments, wrapper: &Path, tmp: &Path, target: &Path) -> bool {
        let _guard = TempGuard::new(vec![tmp.to_path_buf()]);

        let mut command = match Compiler::compiler_cmd(&args.compiler_cmd) {
            Ok(command) => command,
            Err(err) => {
                Ui::warn(format!(
                    "Failed to initialize PCH compiler '{}': {err}; falling back to standard compilation.",
                    args.compiler_cmd
                ));
                return false;
            }
        };

        Compiler::apply_flags(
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
            .arg(wrapper)
            .arg("-o")
            .arg(tmp);

        let output = match command.output() {
            Ok(output) => output,
            Err(err) => {
                Ui::warn(format!(
                    "Failed to run PCH compilation with '{}': {err}; falling back to standard compilation.",
                    args.compiler_cmd
                ));
                return false;
            }
        };

        if !output.status.success() {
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
            Ui::warn(format!(
                "Failed to finalize precompiled header {}: {err}; falling back to standard compilation.",
                target.display()
            ));
            return false;
        }

        true
    }
}
