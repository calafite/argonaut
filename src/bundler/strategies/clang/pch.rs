// author: Walter Linhares
// created: 2026-12-20
// modified: 2026-12-20
//! cached precompiled header management for `<bits/stdc++.h>` under Clang AST dumps.

use crate::bundler::comment::strip_comments;
use crate::utils::paths::PathUtilities;
use crate::utils::process::ProcessUtil;
use crate::utils::temp::TempGuard;
use crate::utils::ui::Ui;
use anyhow::Result;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

/// initial 64-bit FNV-1a offset basis constant.
const FNV_OFFSET: u64 = 0xcbf29ce484222325;

/// 64-bit FNV-1a prime multiplier constant.
const FNV_PRIME: u64 = 0x100000001b3;

/// synthetic wrapper header compiled for `<bits/stdc++.h>` precompilation.
const WRAPPER_HEADER: &str = "#include <bits/stdc++.h>\n";

/// monotonic counter used for collision-free temporary precompiled header paths.
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// stateless manager for cached Clang AST precompiled headers.
pub struct ClangPch;

impl ClangPch {
    /// computes a deterministic 64-bit FNV-1a hexadecimal key for compiler, standard, and headers.
    pub fn cache_key(
        clang_cmd: &str,
        clang_ver: &str,
        std_version: u32,
        headers: &[String],
    ) -> String {
        let mut hash_val = FNV_OFFSET;
        let std_text = std_version.to_string();

        Self::fnv_field(&mut hash_val, clang_cmd.as_bytes());
        Self::fnv_field(&mut hash_val, clang_ver.as_bytes());
        Self::fnv_field(&mut hash_val, std_text.as_bytes());
        for header in headers {
            Self::fnv_field(&mut hash_val, header.as_bytes());
        }

        format!("{hash_val:016x}")
    }

    /// returns `true` when any source buffer includes `<bits/stdc++.h>`.
    pub fn detect_bits(sources: &[&str]) -> bool {
        sources
            .iter()
            .any(|source| source.lines().any(Self::has_bits))
    }

    /// returns `true` when a `#define` directive appears before `#include <bits/stdc++.h>`.
    pub fn has_predefine(entry_text: &str) -> bool {
        let clean_text = strip_comments(entry_text);
        let mut saw_define = false;
        for line in clean_text.lines() {
            if Self::has_bits(line) {
                return saw_define;
            }
            if Self::is_define(line) {
                saw_define = true;
            }
        }
        false
    }

    /// resolves the cache root from `cache_override` or the platform user cache directory.
    pub fn cache_root(cache_override: Option<&Path>) -> Option<PathBuf> {
        match cache_override {
            Some(path) => Some(path.to_path_buf()),
            None => PathUtilities::project_dirs()
                .map(|dirs| dirs.cache_dir().join("pch").join("clang-ast")),
        }
    }

    /// builds a `Command` from `clang_cmd` after verifying its executable via `ProcessUtil`.
    pub fn compiler_cmd(clang_cmd: &str) -> Result<Command> {
        let mut tokens = clang_cmd.split_whitespace();
        let binary = match tokens.next() {
            Some(token) => token,
            None => anyhow::bail!("Clang compiler command cannot be empty"),
        };
        let resolved = match ProcessUtil::find_binary(binary) {
            Some(path) => path,
            None => {
                anyhow::bail!(
                    "Clang compiler '{}' was not found. Install clang++, pass --strategy tree-sitter, or run `argo doctor`.",
                    binary
                );
            }
        };
        let mut command = Command::new(resolved);
        command.args(tokens);
        Ok(command)
    }

    /// queries `<clang_cmd> --version` and returns its trimmed first line.
    pub fn compiler_ver(clang_cmd: &str) -> String {
        let mut command = match Self::compiler_cmd(clang_cmd) {
            Ok(command) => command,
            Err(_) => return clang_cmd.to_string(),
        };
        command.arg("--version");

        let output = match command.output() {
            Ok(output) => output,
            Err(_) => return clang_cmd.to_string(),
        };
        if !output.status.success() {
            return clang_cmd.to_string();
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        match stdout
            .lines()
            .next()
            .map(str::trim)
            .filter(|line| !line.is_empty())
        {
            Some(first_line) => first_line.to_string(),
            None => clang_cmd.to_string(),
        }
    }

    /// prepares or reuses a cached `<bits/stdc++.h>` PCH file and returns its path.
    pub fn prepare_bits(
        clang_cmd: &str,
        std_version: u32,
        cache_override: Option<&Path>,
    ) -> Option<PathBuf> {
        let root = Self::cache_root(cache_override)?;
        let clang_ver = Self::compiler_ver(clang_cmd);
        let headers = vec![String::from("<bits/stdc++.h>")];
        let key = Self::cache_key(clang_cmd, &clang_ver, std_version, &headers);
        let dir = root.join(key);

        if let Err(err) = fs::create_dir_all(&dir) {
            Ui::warn(format!(
                "Failed to create Clang PCH cache directory {}: {err}",
                dir.display()
            ));
            return None;
        }

        let wrapper = Self::write_wrapper(&dir)?;
        let target = dir.join("stdc++.h.pch");
        if target.is_file() {
            return Some(target);
        }

        let temp_path = Self::temp_path(&dir, "stdc++.h.pch");
        if !Self::build_pch(clang_cmd, std_version, &wrapper, &temp_path, &target) {
            return None;
        }
        Some(target)
    }

    /// ensures `argo_bits.hpp` exists inside `dir` and returns its path.
    fn write_wrapper(dir: &Path) -> Option<PathBuf> {
        let wrapper = dir.join("argo_bits.hpp");
        if wrapper.is_file() {
            return Some(wrapper);
        }
        if let Err(err) = fs::write(&wrapper, WRAPPER_HEADER) {
            Ui::warn(format!(
                "Failed to write Clang PCH wrapper {}: {err}",
                wrapper.display()
            ));
            return None;
        }
        Some(wrapper)
    }

    /// builds `wrapper` into `temp_path` and atomically renames it onto `target`.
    fn build_pch(
        clang_cmd: &str,
        std_version: u32,
        wrapper: &Path,
        temp_path: &Path,
        target: &Path,
    ) -> bool {
        let _guard = TempGuard::new(vec![temp_path.to_path_buf()]);
        let mut command = match Self::compiler_cmd(clang_cmd) {
            Ok(command) => command,
            Err(err) => {
                Ui::warn(format!(
                    "Failed to initialize Clang PCH command '{}': {err}",
                    clang_cmd
                ));
                return false;
            }
        };

        command
            .arg(format!("-std=c++{std_version}"))
            .arg("-x")
            .arg("c++-header")
            .arg(wrapper)
            .arg("-o")
            .arg(temp_path);

        let output = match command.output() {
            Ok(output) => output,
            Err(err) => {
                Ui::warn(format!(
                    "Failed to run Clang PCH compilation: {err}; skipping PCH."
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
                "Failed to build Clang PCH ({detail}); skipping PCH."
            ));
            return false;
        }

        if let Err(err) = fs::rename(temp_path, target) {
            Ui::warn(format!(
                "Failed to finalize Clang PCH {}: {err}; skipping PCH.",
                target.display()
            ));
            return false;
        }

        true
    }

    /// checks whether `line` is `#include <bits/stdc++.h>`.
    fn has_bits(line: &str) -> bool {
        let trimmed = line.trim_start();
        let after_hash = match trimmed.strip_prefix('#') {
            Some(rest) => rest.trim_start(),
            None => return false,
        };
        let after_inc = match after_hash.strip_prefix("include") {
            Some(rest) => rest.trim_start(),
            None => return false,
        };
        after_inc.starts_with("<bits/stdc++.h>")
    }

    /// checks whether `line` is a `#define` directive.
    fn is_define(line: &str) -> bool {
        let trimmed = line.trim_start();
        let after_hash = match trimmed.strip_prefix('#') {
            Some(rest) => rest.trim_start(),
            None => return false,
        };
        let after_def = match after_hash.strip_prefix("define") {
            Some(rest) => rest,
            None => return false,
        };
        after_def
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_whitespace())
    }

    /// generates a unique temporary file path inside `dir`.
    fn temp_path(dir: &Path, name: &str) -> PathBuf {
        let seq_id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        dir.join(format!("{name}.tmp.{}.{seq_id}", std::process::id()))
    }

    /// updates FNV-1a `hash_val` with `bytes` and a field separator byte.
    fn fnv_field(hash_val: &mut u64, bytes: &[u8]) {
        Self::fnv_bytes(hash_val, bytes);
        Self::fnv_bytes(hash_val, &[0xff]);
    }

    /// hashes `bytes` into `hash_val` using the 64-bit FNV-1a step.
    fn fnv_bytes(hash_val: &mut u64, bytes: &[u8]) {
        for &byte in bytes {
            *hash_val ^= u64::from(byte);
            *hash_val = hash_val.wrapping_mul(FNV_PRIME);
        }
    }
}

#[cfg(test)]
/// unit tests for Clang AST precompiled header detection and key generation.
mod tests {
    use super::ClangPch;

    /// verifies `cache_key` is deterministic and varies when any key field changes.
    #[test]
    fn key_determinism() {
        let headers = vec![String::from("<bits/stdc++.h>")];
        let base_key = ClangPch::cache_key("clang++", "clang 21", 20, &headers);
        assert_eq!(base_key.len(), 16);
        assert_eq!(
            base_key,
            ClangPch::cache_key("clang++", "clang 21", 20, &headers)
        );
        assert_ne!(
            base_key,
            ClangPch::cache_key("clang++-19", "clang 21", 20, &headers)
        );
        assert_ne!(
            base_key,
            ClangPch::cache_key("clang++", "clang 21", 23, &headers)
        );
    }

    /// verifies `detect_bits` and `has_predefine` handle pre-include macros and comments.
    #[test]
    fn bits_predefine() {
        assert!(ClangPch::detect_bits(&[
            "#include <bits/stdc++.h>\nint main() {}\n"
        ]));
        assert!(!ClangPch::detect_bits(&[
            "#include <vector>\nint main() {}\n"
        ]));

        assert!(ClangPch::has_predefine(
            "#define _GLIBCXX_DEBUG\n#include <bits/stdc++.h>\n"
        ));
        assert!(!ClangPch::has_predefine(
            "#include <bits/stdc++.h>\n#define all(x) x.begin(), x.end()\n"
        ));
        assert!(!ClangPch::has_predefine(
            "// #define FAKE 1\n#include <bits/stdc++.h>\n"
        ));
        assert!(!ClangPch::has_predefine(
            "#define ONLY_LOCAL 1\nint main() {}\n"
        ));
    }
}
