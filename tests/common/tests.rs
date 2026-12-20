// author: Walter Linhares
// created: 2026-12-19
// modified: 2026-12-19
//! unit tests for the shared integration fixtures.

use super::cwd::{DirRestore, lock_cwd};
use super::{CwdGuard, TempWorkspace};

/// confirms separate fixtures receive distinct paths and clean up on drop.
#[test]
fn workspace_cleanup() {
    let first = TempWorkspace::new("argo_common_test");
    let second = TempWorkspace::new("argo_common_test");
    let first_path = first.path.clone();
    let second_path = second.path.clone();
    assert_ne!(first_path, second_path);
    assert!(first_path.is_dir());
    assert!(second_path.is_dir());
    drop(first);
    drop(second);
    assert!(!first_path.exists());
    assert!(!second_path.exists());
}

/// confirms the working directory is restored when its restore value is dropped.
///
/// the lock is held across the before, enter, restore and after observations, so
/// parallel tests that use the guard cannot change the directory between them.
#[test]
fn cwd_restoration() {
    let workspace = TempWorkspace::new("argo_common_test");
    let _lock = lock_cwd();
    let before_dir = std::env::current_dir().expect("working directory should be readable");
    {
        let restore = DirRestore::enter(&workspace.path);
        assert_eq!(restore.original_dir(), before_dir);
        assert_eq!(
            std::env::current_dir().expect("workspace should be current"),
            workspace.path
        );
    }
    assert_eq!(
        std::env::current_dir().expect("working directory should be restored"),
        before_dir
    );
}

/// confirms the guard enters the workspace and remembers the directory it will restore.
///
/// the guard holds the lock, so both observations are stable while it is alive.
#[test]
fn enters_workspace() {
    let workspace = TempWorkspace::new("argo_common_test");
    let guard = CwdGuard::enter(&workspace.path);
    assert_eq!(
        std::env::current_dir().expect("workspace should be current"),
        workspace.path
    );
    assert_ne!(guard.original_dir(), workspace.path);
}

/// confirms fixture writes use the workspace and preserve their contents.
#[test]
fn writes_fixture() {
    let workspace = TempWorkspace::new("argo_common_test");
    let source_path = workspace.write_source("sample.cpp", "int main() {}\n");
    assert_eq!(source_path.parent(), Some(workspace.path.as_path()));
    assert_eq!(
        std::fs::read_to_string(source_path).expect("fixture should remain readable"),
        "int main() {}\n"
    );
}
