// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19

//! behavior tests for the runner service.

use super::*;
use crate::core::compiler::BuildMetadata;
use crate::utils::process::ProcessUtil;
use crate::utils::temp::TempDir;

/// verifies `has_sanitizer` checks build metadata first and falls back to binary symbols.
#[test]
fn sanitizer_detection() {
    let workspace = TempDir::create("sanitizer_detect").expect("create temp dir");
    let layout = ProjectLayout::from_source(&workspace.path().join("sol.cpp"));
    fs::create_dir_all(layout.cache_dir()).expect("create cache dir");

    let binary = layout.binary("sol");
    fs::write(&binary, b"\x7fELF...__asan_init...").expect("write binary");
    assert!(Runner::has_sanitizer(&binary));

    let plain_bin = workspace.path().join("plain.out");
    fs::write(&plain_bin, b"\x7fELF...main...").expect("write plain binary");
    assert!(!Runner::has_sanitizer(&plain_bin));

    let meta = BuildMetadata {
        source_path: workspace.path().join("sol.cpp"),
        source_mtime_secs: 0,
        compiler: "g++".into(),
        std_version: 20,
        mode: String::new(),
        debug: true,
        sanitizers: false,
        include_dirs: Vec::new(),
    };
    let meta_path = layout.build_meta("sol");
    let json = serde_json::to_string(&meta).expect("serialize metadata");
    fs::write(&meta_path, json).expect("write meta");
    assert!(!Runner::has_sanitizer(&binary));
}

/// verifies `run_captured` enforces wall-clock timeouts and drains >64 KB stdout pipes.
#[test]
fn captured_execution() {
    let workspace = TempDir::create("exec_captured").expect("create temp dir");
    let input = workspace.path().join("in.txt");
    fs::write(&input, "").expect("write input");

    if let Some(sleep_bin) = ProcessUtil::find_binary("sleep") {
        let sleep_script = workspace.path().join("sleep_wrapper");
        let quoted_sleep = ProcessUtil::shell_quote(&sleep_bin.to_string_lossy());
        let script = format!("#!/bin/sh\nexec {quoted_sleep} 2\n");
        fs::write(&sleep_script, script).expect("write wrapper");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&sleep_script, fs::Permissions::from_mode(0o755))
                .expect("chmod wrapper");
        }

        let flags = RunnerFlags {
            time_limit_ms: Some(60),
            quiet_meta: true,
            ..RunnerFlags::default()
        };
        let result = Runner::run_captured(&sleep_script, &input, flags)
            .expect("run_captured should succeed on timeout");
        assert!(result.timed_out);
        assert_eq!(result.signal, Some(libc::SIGKILL));
    }

    if let Some(head_bin) = ProcessUtil::find_binary("head") {
        let head_wrapper = workspace.path().join("head_wrapper");
        let quoted_head = ProcessUtil::shell_quote(&head_bin.to_string_lossy());
        let script = format!("#!/bin/sh\nexec {quoted_head} -c 131072 /dev/zero\n");
        fs::write(&head_wrapper, script).expect("write head wrapper");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&head_wrapper, fs::Permissions::from_mode(0o755))
                .expect("chmod head wrapper");
        }

        let flags = RunnerFlags {
            time_limit_ms: Some(2000),
            quiet_meta: true,
            ..RunnerFlags::default()
        };
        let result = Runner::run_captured(&head_wrapper, &input, flags)
            .expect("run_captured should drain >64KB pipes without deadlock");
        assert!(!result.timed_out);
        assert!(result.status.success());
        assert_eq!(result.stdout.len(), 131072);
    }
}
