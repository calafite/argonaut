// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19

//! target architecture detection and cross-compiler selection.

use super::Compiler;
use crate::utils::process::ProcessUtil;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

/// per-compiler cache storing whether `-fsanitize=address,undefined` is supported.
static HAS_SANITIZERS: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();

impl Compiler {
    /// compiler arguments used to probe whether ASan/UBSan are supported.
    const PROBE_FLAGS: [&str; 6] = [
        "-fsanitize=address,undefined",
        "-x",
        "c++",
        "-",
        "-o",
        "/dev/null",
    ];

    /// queries `<compiler_cmd> -dumpmachine` and extracts the leading architecture component.
    pub fn target_arch(compiler_cmd: &str) -> Result<String> {
        let mut command = Self::compiler_cmd(compiler_cmd)?;
        command.arg("-dumpmachine");

        let probe_err = "Failed to probe compiler architecture";
        let output = command.output().context(probe_err)?;

        if !output.status.success() {
            anyhow::bail!("Compiler failed to report target machine");
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let triple = stdout.trim();

        if triple.is_empty() {
            anyhow::bail!("Compiler returned empty target triple");
        }

        let arch = triple.split('-').next().unwrap_or(triple);
        Ok(arch.to_string())
    }

    /// normalizes a target triple architecture name for display.
    pub fn format_arch(arch: &str) -> String {
        match arch.to_lowercase().as_str() {
            "x86_64" | "amd64" => "x86_64".to_string(),
            "i386" | "i486" | "i586" | "i686" | "x86" => "x86".to_string(),
            "aarch64" | "arm64" => "AArch64".to_string(),
            "arm" | "armv7" | "armv7l" | "armv7hl" => "ARM".to_string(),
            "riscv64" => "RISC-V 64".to_string(),
            "riscv32" => "RISC-V 32".to_string(),
            "wasm32" => "WebAssembly".to_string(),
            other => other.to_string(),
        }
    }

    /// ranks a candidate RISC-V C++ compiler binary name, preferring 64-bit Linux/glibc toolchains.
    pub fn rank_riscv(name: &str) -> Option<u8> {
        let is_cpp = name.ends_with("-g++") || name.ends_with("-c++");
        if !is_cpp {
            return None;
        }

        let is_linux = name.contains("linux") || name.contains("glibc");
        if name.starts_with("riscv64-") {
            if is_linux { Some(3) } else { Some(2) }
        } else if name.starts_with("riscv32-") {
            if is_linux { Some(1) } else { Some(0) }
        } else {
            None
        }
    }

    /// selects the highest-ranked executable RISC-V C++ compiler across `search_dirs`.
    fn select_riscv(base_cmd: &str, search_dirs: impl Iterator<Item = PathBuf>) -> String {
        if base_cmd.contains("clang") {
            return format!("{} --target=riscv64", base_cmd);
        }

        let mut best: Option<(u8, String)> = None;

        for dir in search_dirs {
            let entries = match fs::read_dir(dir) {
                Ok(entries) => entries,
                Err(_) => continue,
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let rank = match Self::rank_riscv(&name) {
                    Some(rank) => rank,
                    None => continue,
                };
                if !ProcessUtil::is_executable(&entry.path()) {
                    continue;
                }
                let replace = match &best {
                    Some((best_rank, _)) => rank > *best_rank,
                    None => true,
                };
                if replace {
                    best = Some((rank, name));
                }
            }
        }

        match best {
            Some((_, name)) => name,
            None => "riscv64-linux-gnu-g++".to_string(),
        }
    }

    /// resolves a RISC-V C++ cross-compiler command for `base_cmd` from `PATH`.
    pub fn cross_compiler(base_cmd: &str) -> String {
        if base_cmd.contains("clang") {
            return format!("{} --target=riscv64", base_cmd);
        }

        match std::env::var("PATH") {
            Ok(path) => Self::select_riscv(base_cmd, std::env::split_paths(&path)),
            Err(_) => "riscv64-linux-gnu-g++".to_string(),
        }
    }

    /// probes and caches per-compiler support for address and undefined-behavior sanitizers.
    pub(crate) fn has_sanitizers(compiler_cmd: &str) -> bool {
        let cache = HAS_SANITIZERS.get_or_init(|| Mutex::new(HashMap::new()));

        {
            let guard = match cache.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            if let Some(&supported) = guard.get(compiler_cmd) {
                return supported;
            }
        }

        let supported = Self::run_probe(compiler_cmd);

        let mut guard = match cache.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.insert(compiler_cmd.to_string(), supported);
        supported
    }

    /// runs a minimal sanitizer-enabled translation unit through the compiler.
    /// setup, spawn, input, and compilation failures all report unsupported status.
    fn run_probe(compiler_cmd: &str) -> bool {
        let mut command = match Self::sanitizer_probe(compiler_cmd) {
            Ok(command) => command,
            Err(_) => return false,
        };

        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(_) => return false,
        };

        if let Some(mut stdin) = child.stdin.take() {
            let write_res = stdin.write_all(b"int main() {}\n");
            drop(stdin);
            if write_res.is_err() {
                let _ = child.wait();
                return false;
            }
        }

        match child.wait() {
            Ok(status) => status.success(),
            Err(_) => false,
        }
    }

    /// builds a probe command testing whether `compiler_cmd` supports `-fsanitize=address,undefined`.
    fn sanitizer_probe(compiler_cmd: &str) -> Result<Command> {
        let mut command = Self::compiler_cmd(compiler_cmd)?;
        command.args(Self::PROBE_FLAGS);
        command.stdin(Stdio::piped());
        command.stdout(Stdio::null());
        command.stderr(Stdio::null());
        Ok(command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::temp::TempDir;
    use std::path::Path;

    /// creates a file inside `dir` and marks it executable on Unix when `exec` is true.
    fn create_tool(dir: &Path, name: &str, exec: bool) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, "#!/bin/sh\n").expect("failed to write dummy tool");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if exec { 0o755 } else { 0o644 };
            fs::set_permissions(&path, fs::Permissions::from_mode(mode))
                .expect("failed to set dummy tool permissions");
        }
        path
    }

    /// verifies per-compiler sanitizer caching isolates failures for bogus commands from real compilers.
    #[test]
    fn sanitizer_cache() {
        assert!(!Compiler::has_sanitizers(
            "definitely-nonexistent-compiler-argonaut"
        ));
        assert!(!Compiler::has_sanitizers(
            "another-nonexistent-compiler-argonaut"
        ));
    }

    /// verifies `rank_riscv` scores 64-bit/32-bit Linux/glibc and bare-metal targets accurately.
    #[test]
    fn rank_targets() {
        assert_eq!(Compiler::rank_riscv("riscv64-linux-gnu-g++"), Some(3));
        assert_eq!(
            Compiler::rank_riscv("riscv64-unknown-linux-glibc-c++"),
            Some(3)
        );
        assert_eq!(Compiler::rank_riscv("riscv64-unknown-elf-g++"), Some(2));
        assert_eq!(Compiler::rank_riscv("riscv32-linux-gnu-g++"), Some(1));
        assert_eq!(Compiler::rank_riscv("riscv32-unknown-elf-c++"), Some(0));
        assert_eq!(Compiler::rank_riscv("riscv64-linux-gnu-gcc"), None);
        assert_eq!(Compiler::rank_riscv("x86_64-linux-gnu-g++"), None);
    }

    /// verifies cross-compiler selection checks executable permissions, honors ranking, preserves ties, and falls back.
    #[test]
    fn select_toolchain() {
        let workspace = TempDir::create("cross_compiler").expect("create temp workspace");
        let first_dir = workspace.path().join("bin1");
        let second_dir = workspace.path().join("bin2");
        fs::create_dir_all(&first_dir).expect("create bin1");
        fs::create_dir_all(&second_dir).expect("create bin2");

        create_tool(&first_dir, "riscv64-linux-gnu-g++", false);
        create_tool(&first_dir, "riscv32-linux-gnu-g++", true);
        create_tool(&second_dir, "riscv64-unknown-elf-g++", true);
        fs::create_dir_all(first_dir.join("riscv64-glibc-g++")).expect("create fake dir");

        let third_dir = workspace.path().join("bin3");
        fs::create_dir_all(&third_dir).expect("create bin3");
        create_tool(&third_dir, "riscv64-other-g++", true);

        let selected = Compiler::select_riscv(
            "g++",
            [first_dir.clone(), second_dir.clone(), third_dir.clone()].into_iter(),
        );
        assert_eq!(selected, "riscv64-unknown-elf-g++");

        create_tool(&second_dir, "riscv64-unknown-linux-gnu-g++", true);
        create_tool(&third_dir, "riscv64-linux-musl-g++", true);
        let higher = Compiler::select_riscv("g++", [first_dir, second_dir, third_dir].into_iter());
        assert_eq!(higher, "riscv64-unknown-linux-gnu-g++");

        assert_eq!(
            Compiler::select_riscv("clang++", std::iter::empty()),
            "clang++ --target=riscv64"
        );
        assert_eq!(
            Compiler::select_riscv("g++", std::iter::empty()),
            "riscv64-linux-gnu-g++"
        );
    }
}
