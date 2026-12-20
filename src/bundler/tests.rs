// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19
//! unit tests for bundle orchestration.

use super::*;
use crate::config::settings::Configuration;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// creates a unique temporary directory for bundler tests.
fn temp_workspace(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}_{}_{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// verifies strategy selection between treesitter and topological.
#[test]
fn strategy_selection() {
    let dir = temp_workspace("argo_bundle_strat");

    let helper_h = dir.join("helper.hpp");

    let main_cpp = dir.join("main.cpp");
    std::fs::write(
        &helper_h,
        "int keep_me() { return 7; }\nint drop_me() { return 9; }\n",
    )
    .unwrap();
    std::fs::write(
        &main_cpp,
        "#include \"helper.hpp\"\nint main() { return keep_me(); }\n",
    )
    .unwrap();

    let bundler = Bundler::new(vec![dir.clone()]);

    let ts_out = bundler
        .bundle_with(&main_cpp, BundleStrategyKind::TreeSitter)
        .unwrap();
    let topo_out = bundler
        .bundle_with(&main_cpp, BundleStrategyKind::Topological)
        .unwrap();
    assert!(ts_out.contains("keep_me"));
    assert!(!ts_out.contains("drop_me"));
    assert!(topo_out.contains("keep_me"));
    assert!(topo_out.contains("drop_me"));

    let _ = std::fs::remove_dir_all(&dir);
}

/// verifies valid source passes compiler validation and malformed source returns a diagnostic.
#[test]
fn bundle_verification() {
    let config = Configuration::default();
    assert!(Bundler::verify_bundle("int main() { return 0; }\n", &config).is_ok());

    let err =
        Bundler::verify_bundle("int main() { return missing_symbol; }\n", &config).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("Bundle syntax verification failed:"));
}
