use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::boot_timeout::BootTimeout;
use crate::max_leases::MaxLeases;
use crate::{InstaboxConfigError, InstaboxConfigParts, InstaboxTemplate};

/// A worker's settings, checked to be consistent with each other.
#[derive(Debug, Clone)]
pub struct InstaboxConfig {
    pub(crate) template: InstaboxTemplate,
    pub(crate) state_dir: PathBuf,
    boot_timeout: BootTimeout,
    max_leases: MaxLeases,
}

impl InstaboxConfig {
    pub fn new(parts: InstaboxConfigParts) -> Result<Self, InstaboxConfigError> {
        let max_leases = MaxLeases::new(parts.max_leases)?;
        Ok(Self {
            template: parts.template,
            state_dir: parts.state_dir,
            boot_timeout: BootTimeout::new(parts.boot_timeout)?,
            max_leases,
        })
    }

    pub fn template(&self) -> &InstaboxTemplate {
        &self.template
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn boot_timeout(&self) -> Duration {
        self.boot_timeout.get()
    }

    pub fn max_leases(&self) -> usize {
        usize::from(self.max_leases.get())
    }

    pub(crate) fn max_concurrent_leases(&self) -> u32 {
        u32::from(self.max_leases.get())
    }
}
