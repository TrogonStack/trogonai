use crate::manifest::Manifest;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use trogon_sandbox_contract::GuestExecutionMode;

#[derive(Clone, Copy, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Backend {
    AppleVirtualization,
    Wasmtime,
}

impl Backend {
    fn mode(&self) -> GuestExecutionMode {
        match self {
            Self::AppleVirtualization => GuestExecutionMode::Native,
            Self::Wasmtime => GuestExecutionMode::Wasm,
        }
    }
}

#[derive(Deserialize)]
struct HostReport {
    available: bool,
    backend: Backend,
    guest_arch: trogon_sandbox_contract::GuestArchitecture,
    live_mount: bool,
    #[serde(default)]
    metal: bool,
    #[serde(default)]
    model_relay: bool,
    #[serde(default)]
    git_relay: bool,
    cold_disk_snapshot: bool,
}

pub(crate) async fn check(manifest: &Manifest) -> Result<Backend> {
    let mut command = Command::new(&manifest.host.path);
    command.arg("--doctor");
    if let (Some(module), Some(digest)) = (&manifest.module, &manifest.packed_disk_digest) {
        command
            .arg("--module")
            .arg(&module.path)
            .arg("--disk")
            .arg(&manifest.disk.path)
            .arg("--disk-sha256")
            .arg(digest.hex())
            .arg("--initrd")
            .arg(&manifest.initrd.path)
            .arg("--kernel")
            .arg(&manifest.kernel.path)
            .arg("--memory-mib")
            .arg(manifest.max_memory_mib.to_string())
            .arg("--cpus")
            .arg(manifest.max_cpus.to_string())
            .arg("--boot-args")
            .arg(&manifest.boot_args);
        manifest.configure_wasm_restore(&mut command, None);
    }

    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()?;
    let checked = async {
        let mut bytes = Vec::new();
        child
            .stdout
            .take()
            .context("missing preflight report")?
            .take(8193)
            .read_to_end(&mut bytes)
            .await?;
        ensure!(bytes.len() <= 8192, "invalid host preflight report size");
        ensure!(child.wait().await?.success(), "sandbox host preflight failed");
        let report: HostReport = serde_json::from_slice(&bytes)?;
        let guest = manifest.guest();
        ensure!(
            !manifest.metal || report.metal,
            "host cannot provide the configured Metal device"
        );
        ensure!(
            manifest.model_relay.is_none() || report.model_relay,
            "host cannot provide the configured model relay"
        );
        ensure!(
            manifest.git_relay.is_none() || report.git_relay,
            "host cannot provide the configured Git relay"
        );
        ensure!(
            manifest.cold_disk_snapshots.is_none() || report.cold_disk_snapshot,
            "host cannot capture configured cold disk snapshots"
        );
        ensure!(
            report.available
                && report.backend.mode() == guest.execution_mode
                && report.guest_arch == guest.architecture,
            "sandbox host cannot run the configured guest"
        );
        ensure!(
            manifest.boot_profile().shares.is_empty()
                || (matches!(report.backend, Backend::AppleVirtualization) && report.live_mount),
            "host cannot mount the configured workspaces"
        );
        Ok(report.backend)
    };
    tokio::time::timeout(Duration::from_secs(u64::from(manifest.startup_seconds.get())), checked)
        .await
        .context("host preflight timed out")?
}
