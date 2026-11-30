use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::constants::MAX_LEASES_LIMIT;
use crate::{Agent37ConfigError, Agent37ConfigParts, Agent37Template};

/// A worker's settings, checked to be consistent with each other.
#[derive(Debug, Clone)]
pub struct Agent37Config {
    pub(crate) template: Agent37Template,
    pub(crate) state_dir: PathBuf,
    pub(crate) boot_timeout: Duration,
    pub(crate) max_leases: usize,
}

impl Agent37Config {
    pub fn new(parts: Agent37ConfigParts) -> Result<Self, Agent37ConfigError> {
        if parts.max_leases == 0 || parts.max_leases > MAX_LEASES_LIMIT {
            return Err(Agent37ConfigError::MaxLeases(parts.max_leases));
        }
        if parts.boot_timeout.is_zero() {
            return Err(Agent37ConfigError::BootTimeout);
        }
        Ok(Self {
            template: parts.template,
            state_dir: parts.state_dir,
            boot_timeout: parts.boot_timeout,
            max_leases: parts.max_leases,
        })
    }

    pub fn template(&self) -> &Agent37Template {
        &self.template
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn max_leases(&self) -> usize {
        self.max_leases
    }
}
