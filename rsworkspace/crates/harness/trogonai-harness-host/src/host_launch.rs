//! Starting a fresh copy of this program that this one will not wait for.

use async_trait::async_trait;

/// Why a fresh copy of this program could not be launched.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HostLaunchError {
    /// This host cannot start a detached copy of itself.
    #[error("this host cannot launch a detached process")]
    Unsupported,
    /// The running executable's own path could not be found.
    #[error("the running executable's path is not available")]
    ExecutableNotFound,
    /// The new process did not start.
    #[error("the host process could not be started")]
    SpawnFailed,
}

/// Starting a fresh, detached copy of this program that this one will not
/// wait for.
#[async_trait]
pub trait HostLauncher: Send + Sync {
    /// Launches a detached copy of this program with `args`.
    ///
    /// Returns once the new process has started.
    ///
    /// # Errors
    ///
    /// Returns [`HostLaunchError`] on a host with no way to launch a detached
    /// process, when this program's own executable path is not available, or
    /// when the launch itself failed.
    async fn launch(&self, args: &[&str]) -> Result<(), HostLaunchError>;
}

/// A host-launch seam for hosts that cannot start a detached process.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoHostLauncher;

#[async_trait]
impl HostLauncher for NoHostLauncher {
    async fn launch(&self, _args: &[&str]) -> Result<(), HostLaunchError> {
        Err(HostLaunchError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_with_no_way_to_launch_a_detached_process_says_so_rather_than_failing_obscurely() {
        let launched = futures_executor::block_on(NoHostLauncher.launch(&["--trogonai-internal"]));
        assert_eq!(launched.err(), Some(HostLaunchError::Unsupported));
    }
}
