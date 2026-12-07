use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

/// Monotonic counter ensuring unique temporary workspace paths across concurrent tests.
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// Process-wide mutex serializing tests that mutate the current working directory.
#[allow(dead_code)]
static CWD_LOCK: Mutex<()> = Mutex::new(());

/// RAII temporary workspace directory created under `std::env::temp_dir()` and removed on drop.
#[allow(dead_code)]
pub struct TempWorkspace {
    /// Filesystem path of the temporary workspace directory.
    pub path: PathBuf,
}

impl TempWorkspace {
    /// Creates a uniquely named temporary directory prefixed with `prefix`.
    #[allow(dead_code)]
    pub fn new(prefix: &str) -> Self {
        let pid = std::process::id();
        loop {
            let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let candidate = std::env::temp_dir().join(format!("{prefix}_{pid}_{seq}"));
            if !candidate.exists() {
                fs::create_dir_all(&candidate).expect("failed to create temporary test workspace");
                return Self { path: candidate };
            }
        }
    }

    /// Writes `contents` to `<workspace>/<filename>` and returns the resulting path.
    #[allow(dead_code)]
    pub fn write_source(&self, filename: &str, contents: &str) -> PathBuf {
        let file_path = self.path.join(filename);
        fs::write(&file_path, contents).expect("failed to write C++ source fixture");
        file_path
    }
}

impl Drop for TempWorkspace {
    /// Recursively removes the temporary workspace directory on scope exit.
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// RAII guard that acquires `CWD_LOCK`, switches to a target directory, and restores the
/// original working directory on drop before releasing the lock.
#[allow(dead_code)]
pub struct CwdGuard {
    /// Original working directory captured before switching.
    original_dir: PathBuf,
    /// Mutex guard kept alive until after the original working directory is restored.
    _lock: MutexGuard<'static, ()>,
}

impl CwdGuard {
    /// Acquires `CWD_LOCK` and sets the process current directory to `target`.
    #[allow(dead_code)]
    pub fn enter(target: &Path) -> Self {
        let lock = match CWD_LOCK.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let original_dir = std::env::current_dir().expect("failed to query current directory");
        std::env::set_current_dir(target).expect("failed to switch current directory");
        Self {
            original_dir,
            _lock: lock,
        }
    }
}

impl Drop for CwdGuard {
    /// Restores the original working directory before releasing `CWD_LOCK`.
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.original_dir);
    }
}

/// Writes `source` into `dir/<stem>.cpp`, compiles it with `g++ -std=c++20`, executes the
/// resulting binary, and returns its captured standard output.
#[allow(dead_code)]
pub fn compile_run(dir: &Path, stem: &str, source: &str) -> String {
    let source_path = dir.join(format!("{stem}.cpp"));
    let binary_path = dir.join(format!("{stem}.out"));
    fs::write(&source_path, source).expect("failed to write C++ test source");

    let compile = Command::new("g++")
        .arg("-std=c++20")
        .arg(&source_path)
        .arg("-o")
        .arg(&binary_path)
        .output()
        .expect("failed to invoke g++");
    assert!(
        compile.status.success(),
        "g++ failed to compile {stem}:\nstdout:\n{}\nstderr:\n{}\nsource:\n{}",
        String::from_utf8_lossy(&compile.stdout),
        String::from_utf8_lossy(&compile.stderr),
        source
    );

    let run = Command::new(&binary_path)
        .output()
        .expect("failed to run compiled C++ test binary");
    assert!(
        run.status.success(),
        "compiled binary {stem} exited with failure:\nstderr:\n{}",
        String::from_utf8_lossy(&run.stderr)
    );

    String::from_utf8_lossy(&run.stdout).into_owned()
}
