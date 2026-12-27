use std::process::ExitStatus;

use serde::Deserialize;

use crate::host::{HostError, HostProgram};

/// The line a host's `--doctor` prints.
#[derive(Debug, Deserialize)]
pub(crate) struct HostReport {
    available: bool,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    cpus: Option<u32>,
    #[serde(default)]
    memory_mib: Option<u32>,
    /// What the sandboxes may reach.
    #[serde(default)]
    egress: Option<String>,
}

impl HostReport {
    /// The worker advertises the size and the missing network, so the host has to confirm both.
    pub(crate) fn check(self, program: &HostProgram, status: ExitStatus) -> Result<(), HostError> {
        if !self.available || !status.success() {
            return Err(HostError::Unavailable(self.reason.unwrap_or_default()));
        }
        let size = (Some(program.cpus), Some(program.memory_mib));
        if (self.cpus, self.memory_mib) != size || self.egress.as_deref() != Some("none") {
            return Err(HostError::OtherSandbox);
        }
        Ok(())
    }
}
