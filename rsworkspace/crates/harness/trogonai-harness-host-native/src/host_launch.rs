//! Starting a fresh, detached copy of this program on the machine.

#[cfg(unix)]
use std::os::unix::process::CommandExt as _;
use std::process::Stdio;

use async_trait::async_trait;
use trogonai_harness_host::host_launch::{HostLaunchError, HostLauncher};

/// Launches a detached copy of this program by reaching the platform
/// directly.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeHostLauncher;

impl NativeHostLauncher {
    /// A launcher that reaches the platform directly.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl HostLauncher for NativeHostLauncher {
    async fn launch(&self, args: &[&str]) -> Result<(), HostLaunchError> {
        let executable = std::env::current_exe().map_err(|_| HostLaunchError::ExecutableNotFound)?;

        let mut os = std::process::Command::new(executable);
        os.args(args);
        os.stdin(Stdio::null());
        os.stdout(Stdio::null());
        os.stderr(Stdio::null());
        own_group(&mut os);

        let child = os.spawn().map_err(|_| HostLaunchError::SpawnFailed)?;
        detach_reaper(child).map_err(|_| HostLaunchError::SpawnFailed)
    }
}

#[cfg(unix)]
fn own_group(os: &mut std::process::Command) {
    os.process_group(0);
}

#[cfg(not(unix))]
fn own_group(_os: &mut std::process::Command) {}

/// Hands `child` to a thread that does nothing but wait for it, so a launched
/// host does not outlive its exit as a zombie.
fn detach_reaper(mut child: std::process::Child) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name(String::from("trogonai-host-reaper"))
        .spawn(move || {
            let _ = child.wait();
        })
        .map(drop)
}

#[cfg(test)]
mod tests;
