// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19
use crate::utils::process::ProcessUtil;
use anyhow::{Context, Result};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// specification for a supported system clipboard utility.
struct ClipboardTool {
    /// executable name probed on `PATH` and returned on success.
    name: &'static str,
    /// arguments passed to the executable so stdin is copied to the system clipboard.
    arguments: &'static [&'static str],
}

/// ordered list of clipboard utilities probed by [`Clipboard::copy_text`].
const CLIPBOARD_TOOLS: [ClipboardTool; 4] = [
    ClipboardTool {
        name: "wl-copy",
        arguments: &[],
    },
    ClipboardTool {
        name: "xclip",
        arguments: &["-selection", "clipboard"],
    },
    ClipboardTool {
        name: "xsel",
        arguments: &["--clipboard", "--input"],
    },
    ClipboardTool {
        name: "pbcopy",
        arguments: &[],
    },
];

/// cross-platform clipboard helper delegating to installed Wayland, X11, or macOS utilities.
pub struct Clipboard;

impl Clipboard {
    /// copies `text` to the system clipboard using the first working clipboard utility on `PATH`
    /// (`wl-copy`, `xclip`, `xsel`, or `pbcopy`) and returns the tool name on success.
    pub fn copy_text(text: &str) -> Result<String> {
        let mut found_any = false;
        let mut failures = Vec::new();

        for tool in &CLIPBOARD_TOOLS {
            let executable = match ProcessUtil::find_binary(tool.name) {
                Some(path) => path,
                None => continue,
            };
            found_any = true;

            match Self::run_tool(&executable, tool.arguments, text) {
                Ok(()) => return Ok(tool.name.to_string()),
                Err(error) => failures.push(format!("{}: {:#}", tool.name, error)),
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

    /// spawns the selected utility with configured arguments, pipes text into stdin, and verifies zero exit status.
    fn run_tool(executable: &Path, arguments: &[&str], text: &str) -> Result<()> {
        let spawn_error = || format!("failed to spawn {}", executable.display());
        let mut child = Command::new(executable)
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(spawn_error)?;

        let write_result = match child.stdin.take() {
            Some(mut stdin) => stdin
                .write_all(text.as_bytes())
                .and_then(|()| stdin.flush()),
            None => Err(std::io::Error::other("missing piped stdin handle")),
        };

        let wait_error = || format!("failed waiting for {}", executable.display());
        let status = child.wait().with_context(wait_error)?;

        if let Err(error) = write_result {
            return Err(error).context("failed writing text to clipboard stdin");
        }

        if !status.success() {
            anyhow::bail!("exited with status {}", status);
        }

        Ok(())
    }
}
