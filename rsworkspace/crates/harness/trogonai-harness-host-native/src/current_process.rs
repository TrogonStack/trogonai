//! This machine's own account, over `rustix::process::getuid`.
//!
//! The same primitive [`crate::identity::profile_user`] already calls to name
//! a terminal authority's home directory. This reaches it as the number
//! itself rather than a formatted display string, for a caller comparing it
//! against a file's [`trogonai_harness_host::Stat::owner`].

use async_trait::async_trait;
use trogonai_harness_host::{CurrentProcess, CurrentProcessError, UserId};

/// This machine's own account, read directly from the platform.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeCurrentProcess;

impl NativeCurrentProcess {
    /// A reader of this process's own account.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl CurrentProcess for NativeCurrentProcess {
    fn user(&self) -> Result<UserId, CurrentProcessError> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            Ok(UserId::new(rustix::process::getuid().as_raw()))
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            Err(CurrentProcessError::Unsupported)
        }
    }
}

#[cfg(test)]
mod tests;
