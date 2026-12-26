use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;
use trogon_sandbox_contract::{Digest, DomainPattern};

use crate::constants::{START_LIMIT, UNCUT_OUTPUT_BYTES};
use crate::host::HostError;
use crate::host::host_report::HostReport;

/// The host binary and the options every host of this worker starts with. Options named after a wasmkernel config key
/// set that key.
#[derive(Debug, Clone)]
pub struct HostProgram {
    pub binary: PathBuf,
    /// Folder with the operator's kernel set.
    pub kernels: PathBuf,
    /// Digest of that folder's `SHA256SUMS`.
    pub kernels_sha256: Digest,
    /// Shared by all hosts. It holds code they run.
    pub cache_dir: PathBuf,
    pub cpus: u32,
    pub memory_mib: u32,
    pub prepare: String,
    /// Host names `prepare` may reach. The sandboxes have no network either way.
    pub prepare_allow_hosts: Vec<DomainPattern>,
    pub prepare_time_limit_seconds: u64,
    pub max_time_limit_seconds: u64,
    pub max_running_per_sandbox: u32,
    pub max_tasks: u32,
}

impl HostProgram {
    /// The command of a host that runs a lease with its state in `state_dir`.
    pub(crate) fn lease_command(&self, state_dir: &Path) -> Command {
        let mut command = self.command();
        command.arg("--state-dir").arg(state_dir);
        command
    }

    /// How long a host may take until its sandbox runs. The first one builds the base.
    pub(crate) fn start_limit(&self) -> Duration {
        START_LIMIT + Duration::from_secs(self.prepare_time_limit_seconds)
    }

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

    /// The variables of the worker can hold credentials, so a host gets none. A process group of its own keeps a
    /// Ctrl-C at the worker's terminal from ending the hosts before the worker has.
    fn command(&self) -> Command {
        let mut command = Command::new(&self.binary);
        command
            .env_clear()
            .process_group(0)
            .kill_on_drop(true)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .arg("--kernels")
            .arg(&self.kernels)
            .args(["--kernels-sha256", self.kernels_sha256.as_str()])
            .arg("--cache-dir")
            .arg(&self.cache_dir)
            .args(["--cpus", &self.cpus.to_string()])
            .args(["--memory-mib", &self.memory_mib.to_string()])
            // One argument, so that a script that starts with a dash is not read as an option.
            .arg(format!("--prepare={}", self.prepare))
            .args(
                self.prepare_allow_hosts
                    .iter()
                    .map(|host| format!("--prepare-allow-hosts={host}")),
            )
            .args([
                "--prepare-time-limit-seconds",
                &self.prepare_time_limit_seconds.to_string(),
            ])
            .args(["--max-time-limit-seconds", &self.max_time_limit_seconds.to_string()])
            .args(["--max-output-bytes", &UNCUT_OUTPUT_BYTES.to_string()])
            .args(["--max-running-per-sandbox", &self.max_running_per_sandbox.to_string()])
            .args(["--max-tasks", &self.max_tasks.to_string()]);
        command
    }
}
