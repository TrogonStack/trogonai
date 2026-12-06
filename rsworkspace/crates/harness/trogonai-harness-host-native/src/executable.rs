//! Where this program's own executable is, over `std::env::current_exe`.
//!
//! [`trogonai_harness_host_native::host_launch::NativeHostLauncher`]: crate::host_launch::NativeHostLauncher

use std::path::PathBuf;

use trogonai_harness_host::{ExecutablePathError, RunningExecutable};

/// The running program's own executable path, read directly from the platform.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeRunningExecutable;

impl NativeRunningExecutable {
    /// A reader of this program's own executable path.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl RunningExecutable for NativeRunningExecutable {
    fn reported_path(&self) -> Result<PathBuf, ExecutablePathError> {
        std::env::current_exe().map_err(|_| ExecutablePathError::NotFound)
    }
}

#[cfg(test)]
mod tests;
