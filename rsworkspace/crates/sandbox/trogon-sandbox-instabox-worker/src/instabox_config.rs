use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::constants::MAX_LEASES_LIMIT;
use crate::{InstaboxConfigError, InstaboxConfigParts, InstaboxTemplate};

/// A worker's settings, checked to be consistent with each other.
#[derive(Debug, Clone)]
pub struct InstaboxConfig {
    pub(crate) template: InstaboxTemplate,
    pub(crate) state_dir: PathBuf,
    pub(crate) boot_timeout: Duration,
    pub(crate) max_leases: usize,
}

impl InstaboxConfig {
    pub fn new(parts: InstaboxConfigParts) -> Result<Self, InstaboxConfigError> {
        if parts.max_leases == 0 || parts.max_leases > MAX_LEASES_LIMIT {
            return Err(InstaboxConfigError::MaxLeases(parts.max_leases));
        }
        if parts.boot_timeout.is_zero() {
            return Err(InstaboxConfigError::BootTimeout);
        }
        Ok(Self {
            template: parts.template,
            state_dir: parts.state_dir,
            boot_timeout: parts.boot_timeout,
            max_leases: parts.max_leases,
        })
    }

    pub fn template(&self) -> &InstaboxTemplate {
        &self.template
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn boot_timeout(&self) -> Duration {
        self.boot_timeout
    }

    pub fn max_leases(&self) -> usize {
        self.max_leases
    }
}
