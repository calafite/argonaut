// author: Walter Linhares
// created: 2026-06-23
// modified: 2026-12-19

/// networking syscalls blocked in the child seccomp sandbox.
const NET_DENYLIST: [&str; 10] = [
    "socket", "connect", "accept", "accept4", "bind", "listen", "sendto", "recvfrom", "sendmsg",
    "recvmsg",
];

/// process creation and namespace manipulation syscalls always blocked by the sandbox.
const PROC_DENYLIST: [&str; 5] = ["fork", "vfork", "ptrace", "unshare", "setns"];

/// thread creation syscalls blocked unless `SandboxConfig::allow_threads` is enabled.
const THREAD_SYSCALLS: [&str; 2] = ["clone", "clone3"];

/// destructive filesystem syscalls that fail with `EPERM` inside the sandbox.
const FS_DENYLIST: [&str; 7] = [
    "unlink", "unlinkat", "rmdir", "rename", "renameat", "chmod", "fchmod",
];

/// configuration options controlling syscall restrictions in the seccomp sandbox.
#[derive(Debug, Clone, Copy, Default)]
pub struct SandboxConfig {
    /// whether thread creation syscalls (`clone`, `clone3`) are permitted (e.g. for sanitizers).
    pub allow_threads: bool,
}

/// installs a seccomp-bpf filter restricting networking, process spawning, and filesystem mutations.
#[cfg(target_os = "linux")]
pub fn apply_sandbox(config: SandboxConfig) -> Result<(), String> {
    use libseccomp::{ScmpAction, ScmpFilterContext, error::SeccompError};

    let init_err = |err: SeccompError| format!("Failed to initialise BPF context: {err}");
    let mut filter = ScmpFilterContext::new(ScmpAction::Allow).map_err(init_err)?;

    register_rules(&mut filter, &NET_DENYLIST, ScmpAction::KillProcess)?;
    register_rules(&mut filter, &PROC_DENYLIST, ScmpAction::KillProcess)?;
    if !config.allow_threads {
        register_rules(&mut filter, &THREAD_SYSCALLS, ScmpAction::KillProcess)?;
    }
    register_rules(&mut filter, &FS_DENYLIST, ScmpAction::Errno(libc::EPERM))?;

    let commit_err = |err: SeccompError| format!("Failed to commit seccomp filter: {err}");
    filter.load().map_err(commit_err)?;
    Ok(())
}

/// registers a uniform seccomp `action` for each named syscall present on the host architecture.
fn register_rules(
    filter: &mut libseccomp::ScmpFilterContext,
    syscalls: &[&str],
    action: libseccomp::ScmpAction,
) -> Result<(), String> {
    for &name in syscalls {
        if let Ok(syscall) = libseccomp::ScmpSyscall::from_name(name) {
            let rule_err = |err: libseccomp::error::SeccompError| {
                format!("Failed to add rule for '{name}': {err}")
            };
            filter.add_rule(action, syscall).map_err(rule_err)?;
        }
    }
    Ok(())
}
