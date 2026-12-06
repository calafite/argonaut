use anyhow::{Context, Result};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Specification for a supported system clipboard utility.
struct ClipboardTool {
    /// Executable name probed on `PATH` and returned on success.
    name: &'static str,
    /// Arguments passed to the executable so stdin is copied to the system clipboard.
    args: &'static [&'static str],
}

/// Ordered list of clipboard utilities probed by [`Clipboard::copy_text`].
const CLIPBOARD_TOOLS: [ClipboardTool; 4] = [
    ClipboardTool {
        name: "wl-copy",
        args: &[],
    },
    ClipboardTool {
        name: "xclip",
        args: &["-selection", "clipboard"],
    },
    ClipboardTool {
        name: "xsel",
        args: &["--clipboard", "--input"],
    },
    ClipboardTool {
        name: "pbcopy",
        args: &[],
    },
];

/// Cross-platform clipboard helper delegating to installed Wayland, X11, or macOS utilities.
pub struct Clipboard;

impl Clipboard {
    /// Copies `text` to the system clipboard using the first working clipboard utility on `PATH`
    /// (`wl-copy`, `xclip`, `xsel`, or `pbcopy`) and returns the tool name on success.
    pub fn copy_text(text: &str) -> Result<String> {
        let mut found_any = false;
        let mut failures = Vec::new();

        for tool in &CLIPBOARD_TOOLS {
            let executable = match Self::resolve_on_path(tool.name) {
                Some(path) => path,
                None => continue,
            };
            found_any = true;

            match Self::run_tool(&executable, tool.args, text) {
                Ok(()) => return Ok(tool.name.to_string()),
                Err(err) => failures.push(format!("{}: {:#}", tool.name, err)),
            }
        }

        if !found_any {
            anyhow::bail!(
                "No supported clipboard utility found on PATH. Install one of: wl-copy, xclip, xsel, pbcopy."
            );
        }

        anyhow::bail!(
            "All available clipboard utilities failed (supported: wl-copy, xclip, xsel, pbcopy): {}",
            failures.join("; ")
        );
    }

    /// Spawns `executable` with `args`, pipes `text` into stdin, and verifies zero exit status.
    fn run_tool(executable: &Path, args: &[&str], text: &str) -> Result<()> {
        let mut child = Command::new(executable)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("failed to spawn {}", executable.display()))?;

        let write_result = match child.stdin.take() {
            Some(mut stdin) => stdin
                .write_all(text.as_bytes())
                .and_then(|()| stdin.flush()),
            None => Err(std::io::Error::other("missing piped stdin handle")),
        };

        let status = child
            .wait()
            .with_context(|| format!("failed waiting for {}", executable.display()))?;

        if let Err(err) = write_result {
            return Err(err).context("failed writing text to clipboard stdin");
        }

        if !status.success() {
            anyhow::bail!("exited with status {}", status);
        }

        Ok(())
    }

    /// Searches `PATH` for an executable file named `tool_name`.
    fn resolve_on_path(tool_name: &str) -> Option<PathBuf> {
        let path_env = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path_env) {
            let candidate = dir.join(tool_name);
            if Self::is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    /// Returns `true` when `path` exists, is a regular file, and carries executable permissions.
    fn is_executable_file(path: &Path) -> bool {
        let meta = match fs::metadata(path) {
            Ok(meta) => meta,
            Err(_) => return false,
        };
        if !meta.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            true
        }
    }
}
