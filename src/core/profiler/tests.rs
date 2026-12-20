// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19
//! profiler build-context and runtime isolation tests.

use super::Profiler;
use super::bundle;
use super::context::BuildContext;
use crate::config::settings::Configuration;
use crate::core::compiler::BuildMetadata;
use anyhow::Result;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// verify build metadata takes precedence over configuration defaults.
#[test]
fn metadata_priority() {
    let config = Configuration::default();
    let build_metadata = BuildMetadata {
        source_path: PathBuf::from("/tmp/sol.cpp"),
        source_mtime_secs: 1,
        compiler: "clang++".to_string(),
        std_version: 23,
        mode: "o3".to_string(),
        debug: false,
        sanitizers: false,
        include_dirs: vec![PathBuf::from("/custom/inc")],
    };

    let build_context = BuildContext::resolve(Some(&build_metadata), &config, None);
    assert_eq!(build_context.std_version, 23);
    assert_eq!(build_context.mode, "o3");
    assert_eq!(build_context.include_dirs, vec!["/custom/inc"]);
}

/// verify configuration supplies defaults when build metadata is absent.
#[test]
fn config_fallback() {
    let mut config = Configuration::default();
    config.build.std = 17;
    config.build.include_dirs = vec!["/opt/cp/include".to_string()];

    let build_context = BuildContext::resolve(None, &config, None);
    assert_eq!(build_context.std_version, 17);
    assert_eq!(build_context.mode, "");
    assert_eq!(build_context.include_dirs, vec!["/opt/cp/include"]);
}

/// confirm separate profiler runs retain distinct runtime directories through child exit.
#[test]
fn runtime_isolation() -> Result<()> {
    let (first_directory, first_path) = Profiler::profiler_script()?;
    let (second_directory, second_path) = Profiler::profiler_script()?;
    bundle::materialize(&first_path)?;
    bundle::materialize(&second_path)?;

    assert_ne!(first_path.parent(), second_path.parent());
    let first_child = Command::new("python3")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .arg("-B")
        .arg(&first_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let second_child = Command::new("python3")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .arg("-B")
        .arg(&second_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let first_output = first_child.wait_with_output()?;
    let second_output = second_child.wait_with_output()?;

    assert!(first_output.status.success());
    assert!(second_output.status.success());
    assert!(
        String::from_utf8_lossy(&first_output.stdout)
            .contains("@@ARGO_ERR@@Insufficient arguments")
    );
    assert!(
        String::from_utf8_lossy(&second_output.stdout)
            .contains("@@ARGO_ERR@@Insufficient arguments")
    );
    assert!(first_directory.path().exists());
    assert!(second_directory.path().exists());
    Ok(())
}
