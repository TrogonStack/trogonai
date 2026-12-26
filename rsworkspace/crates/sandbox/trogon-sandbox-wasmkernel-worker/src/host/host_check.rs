use std::process::Stdio;

use crate::host::host_report::HostReport;
use crate::host::{HostError, HostProgram};

impl HostProgram {
    /// Has the host start a sandbox with these options, run a command and take a snapshot. This also builds the base
    /// every lease starts from.
    pub async fn check(&self) -> Result<(), HostError> {
        let mut command = self.command();
        command.arg("--doctor").stdin(Stdio::null());
        let output = tokio::time::timeout(self.start_limit(), command.output())
            .await
            .map_err(|_| HostError::NotReady)?
            .map_err(HostError::Spawn)?;
        let report: HostReport = serde_json::from_slice(&output.stdout).map_err(|_| HostError::NoReport)?;
        report.check(self, output.status)
    }
}
