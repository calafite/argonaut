// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19
//! embed and materialize the standalone python profiler package.

use anyhow::{Context, Result};
use std::fs;
use std::path::Path;

/// writes the root script and its embedded Python modules beside each other.
pub(super) fn materialize(script_path: &Path) -> Result<()> {
    let script_dir = script_path
        .parent()
        .context("profiler script path has no parent directory")?;
    fs::create_dir_all(script_dir).context("failed to create profiler script directory")?;
    fs::write(script_path, include_str!("../profiler.py"))
        .context("failed to write embedded profiler script")?;

    let module_dir = script_dir.join("profiler_modules");
    fs::create_dir_all(&module_dir).context("failed to create profiler module directory")?;
    write_module(
        &module_dir,
        "__init__.py",
        include_str!("../profiler_modules/__init__.py"),
    )?;
    write_module(
        &module_dir,
        "common.py",
        include_str!("../profiler_modules/common.py"),
    )?;
    write_module(
        &module_dir,
        "perf.py",
        include_str!("../profiler_modules/perf.py"),
    )?;
    write_module(
        &module_dir,
        "mca.py",
        include_str!("../profiler_modules/mca.py"),
    )?;
    write_module(
        &module_dir,
        "report.py",
        include_str!("../profiler_modules/report.py"),
    )?;
    Ok(())
}

/// writes one embedded python module into the materialized package directory.
fn write_module(module_dir: &Path, filename: &str, source: &str) -> Result<()> {
    let module_path = module_dir.join(filename);
    let write_error = || {
        format!(
            "failed to write embedded profiler module: {}",
            module_path.display()
        )
    };
    fs::write(&module_path, source).with_context(write_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::temp::TempDir;
    use std::fs;
    use std::process::Command;

    /// loads local Python modules despite a foreign package with the same name.
    #[test]
    fn imports_local() -> Result<()> {
        let temp_dir = TempDir::create("profiler_bundle")?;
        let foreign_dir = TempDir::create("profiler_foreign")?;
        let script_path = temp_dir.path().join("profiler.py");
        let foreign_package = foreign_dir.path().join("profiler_modules");
        fs::create_dir_all(&foreign_package)?;
        fs::write(foreign_package.join("__init__.py"), "foreign = True\n")?;
        materialize(&script_path)?;

        let python_check = concat!(
            "import runpy, sys; ",
            "sys.path.insert(0, sys.argv[2]); import profiler_modules; ",
            "module = runpy.run_path(sys.argv[1], run_name='profiler_bundle'); ",
            "regions = module['parse_mca']('[0] Code Region - hot_loop\\nIPC: 1.5'); ",
            "assert regions == [('hot_loop', {'IPC': 1.5})], regions"
        );
        let output = Command::new("python3")
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .arg("-B")
            .arg("-c")
            .arg(python_check)
            .arg(&script_path)
            .arg(foreign_dir.path())
            .output()
            .context("failed to execute materialized Python profiler")?;
        if !output.status.success() {
            anyhow::bail!(
                "materialized Python profiler failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(())
    }
}
