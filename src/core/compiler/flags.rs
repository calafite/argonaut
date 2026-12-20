// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19

//! compiler flag constants and command configuration.

use super::Compiler;
use crate::utils::ui::Ui;
use std::path::PathBuf;
use std::process::Command;

impl Compiler {
    /// default warning and local macro flags applied to c++ builds.
    pub(crate) const WARNING_FLAGS: [&str; 4] = ["-Wall", "-Wextra", "-Wshadow", "-DLOCAL"];

    /// sanitizer flags enabled for debug c++ builds when supported.
    const SANITIZER_FLAGS: [&str; 2] = ["-fsanitize=address,undefined", "-fno-omit-frame-pointer"];

    /// optimization and debug-info flags for debug builds.
    const DEBUG_FLAGS: [&str; 2] = ["-g", "-O1"];

    /// default release optimization flag.
    const OPTIMISED_DEFAULT: &str = "-O2";

    /// aggressive release optimization flag for `o3` mode.
    const OPTIMISED_MAXIMUM: &str = "-O3";

    /// fast-math release optimization flags for `ofast` mode.
    const OPTIMISED_BREAKING: [&str; 2] = ["-O3", "-ffast-math"];

    /// applies language standard, warning, diagnostic color, and optimization/sanitizer flags to `command`.
    pub(crate) fn apply_flags(
        command: &mut Command,
        std_ver: u32,
        mode: &str,
        debug: bool,
        compiler_cmd: &str,
        color_diag: bool,
        is_asm: bool,
    ) {
        Self::common_flags(command, std_ver, color_diag, is_asm);

        if debug {
            Self::debug_flags(command, compiler_cmd, is_asm);
        } else {
            Self::release_flags(command, mode);
        }
    }

    /// appends language standard, warning, and diagnostic color flags to `command`.
    fn common_flags(command: &mut Command, std_ver: u32, color_diag: bool, is_asm: bool) {
        if !is_asm {
            command.arg(format!("-std=c++{}", std_ver));
            command.args(Self::WARNING_FLAGS);
        }

        if color_diag {
            command.arg("-fdiagnostics-color=always");
        }
    }

    /// appends `-I <dir>` flags for every include directory in `include_dirs`.
    pub(super) fn include_flags(command: &mut Command, include_dirs: &[PathBuf]) {
        for dir in include_dirs {
            command.arg("-I").arg(dir);
        }
    }

    /// applies debug optimization flags and enables sanitizers for c++ targets when supported.
    fn debug_flags(command: &mut Command, compiler_cmd: &str, is_asm: bool) {
        command.args(Self::DEBUG_FLAGS);

        if !is_asm && Self::has_sanitizers(compiler_cmd) {
            command.args(Self::SANITIZER_FLAGS);
        }
    }

    /// applies release optimization flags according to `mode` (`ofast`, `o3`, or default `-O2`).
    fn release_flags(command: &mut Command, mode: &str) {
        match mode {
            "ofast" => {
                command.args(Self::OPTIMISED_BREAKING);
            }
            "o3" => {
                command.arg(Self::OPTIMISED_MAXIMUM);
            }
            _ => {
                command.arg(Self::OPTIMISED_DEFAULT);
            }
        }
    }

    /// prints build mode or sanitizer status metadata to the terminal ui.
    pub(super) fn mode_meta(debug: bool, mode: &str, compiler_cmd: &str, is_asm: bool) {
        if debug {
            if is_asm {
                Ui::meta("sanitizers", "disabled (assembly)");
            } else if Self::has_sanitizers(compiler_cmd) {
                Ui::meta("sanitizers", "address, undefined");
            } else {
                Ui::meta("sanitizers", "unavailable");
            }
            return;
        }

        match mode {
            "ofast" => Ui::meta("mode", Self::OPTIMISED_BREAKING.join(" ")),
            "o3" => Ui::meta("mode", Self::OPTIMISED_MAXIMUM),
            _ => Ui::meta("mode", Self::OPTIMISED_DEFAULT),
        }
    }
}
