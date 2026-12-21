//! This process's own descriptor ceiling, over `getrlimit`/`setrlimit`.
//!
//! A `RLIM_INFINITY` ceiling reaches `rustix` as [`None`] and is reported
//! here as [`u64::MAX`]: a caller asking whether it has room enough compares
//! numbers, and no ceiling is the same answer as the highest one there is.

use trogonai_harness_host::{FileDescriptorBudget, FileDescriptorLimit, FileDescriptorLimitError};

/// This machine's own descriptor ceiling, read directly from the platform.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeFileDescriptorLimit;

impl NativeFileDescriptorLimit {
    /// A reader and raiser of this process's descriptor ceiling.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl FileDescriptorLimit for NativeFileDescriptorLimit {
    fn budget(&self) -> Result<FileDescriptorBudget, FileDescriptorLimitError> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let limit = rustix::process::getrlimit(rustix::process::Resource::Nofile);
            Ok(FileDescriptorBudget::new(
                limit.current.unwrap_or(u64::MAX),
                limit.maximum.unwrap_or(u64::MAX),
            ))
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            Err(FileDescriptorLimitError::Unsupported)
        }
    }

    fn raise_to(&self, target: u64) -> Result<(), FileDescriptorLimitError> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let mut limit = rustix::process::getrlimit(rustix::process::Resource::Nofile);
            limit.current = Some(target);
            rustix::process::setrlimit(rustix::process::Resource::Nofile, limit)
                .map_err(|errno| FileDescriptorLimitError::Refused(errno.to_string()))
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = target;
            Err(FileDescriptorLimitError::Unsupported)
        }
    }
}

#[cfg(test)]
mod tests;
