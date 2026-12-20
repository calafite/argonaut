// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19

//! compiler build arguments and their consuming builder methods.

use std::path::{Path, PathBuf};

/// builder configuring compiler invocation flags, target paths, and logging behavior.
pub struct BuildArguments {
    /// source file path to compile.
    pub file: PathBuf,
    /// include search paths passed as `-I` flags.
    pub include_dirs: Vec<PathBuf>,
    /// compiler executable and optional base flags.
    pub compiler_cmd: String,
    /// optimization mode (`o3`, `ofast`, or default `-O2`).
    pub mode: String,
    /// whether debug flags and sanitizers should be enabled.
    pub debug: bool,
    /// c++ standard version passed to `-std=c++<n>`.
    pub std_version: u32,
    /// whether compiler diagnostics should be captured to `.argo/<stem>.errors`.
    pub log_file: bool,
    /// whether `<bits/stdc++.h>` precompiled header caching is enabled.
    pub pch: bool,
}

impl Default for BuildArguments {
    /// returns default `BuildArguments` using c++20 with logging and debug disabled.
    fn default() -> Self {
        Self::new()
    }
}

impl BuildArguments {
    /// creates an empty `BuildArguments` builder defaulting to c++20.
    pub fn new() -> Self {
        Self {
            file: PathBuf::new(),
            include_dirs: Vec::new(),
            compiler_cmd: String::new(),
            mode: String::new(),
            debug: false,
            std_version: 20,
            log_file: false,
            pch: false,
        }
    }

    /// sets the target source file path.
    pub fn file(mut self, path: &Path) -> Self {
        self.file = path.to_path_buf();
        self
    }

    /// enables or disables debug mode compilation.
    pub fn debug(mut self, debug: bool) -> Self {
        self.debug = debug;
        self
    }

    /// sets the include search directories passed to the compiler.
    pub fn includes(mut self, paths: &[PathBuf]) -> Self {
        self.include_dirs = paths.to_vec();
        self
    }

    /// sets the compiler command string.
    pub fn cmd(mut self, cmd: impl Into<String>) -> Self {
        self.compiler_cmd = cmd.into();
        self
    }

    /// sets the c++ standard version.
    pub fn std(mut self, version: u32) -> Self {
        self.std_version = version;
        self
    }

    /// enables or disables writing compiler diagnostics to an error log file.
    pub fn log(mut self, value: bool) -> Self {
        self.log_file = value;
        self
    }

    /// sets the release optimization mode string.
    pub fn mode(mut self, mode: impl Into<String>) -> Self {
        self.mode = mode.into();
        self
    }

    /// enables or disables `<bits/stdc++.h>` precompiled header caching.
    pub fn pch(mut self, enabled: bool) -> Self {
        self.pch = enabled;
        self
    }
}
