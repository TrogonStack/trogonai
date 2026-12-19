use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};
use trogon_std::env::{ReadEnv as _, SystemEnv};

use anyhow::{Context, Result, ensure};
use async_nats::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use trogon_sandbox_contract::{TenantId, WorkerHeartbeat, WorkerId};
use trogon_sandbox_protocol::tenant_kv_key;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShareInput {
    tenant: TenantId,
    directory: PathBuf,
    #[serde(default)]
    writable: bool,
}

#[derive(Serialize)]
struct HostMountPolicyFixture {
    path_prefixes: Vec<String>,
}

pub async fn seed(client: &Client, tenant: &TenantId, manifest: &Value) -> Result<()> {
    match SystemEnv.var_os("TROGON_SANDBOX_TEST_HOST_MOUNTS") {
        None => return Ok(()),
        Some(value) if value == OsStr::new("1") => {}
        Some(_) => anyhow::bail!("host mount fixture requires explicit opt-in value 1"),
    }
    let supplied_root = PathBuf::from(
        SystemEnv
            .var_os("TROGON_SANDBOX_TEST_HOST_MOUNT_ROOT")
            .context("missing private host mount fixture root")?,
    );
    let root = supplied_root.canonicalize()?;
    ensure!(
        root == supplied_root && root.parent().is_some(),
        "host mount fixture root must be canonical"
    );
    let shares: Vec<ShareInput> = serde_json::from_value(
        manifest
            .get("shares")
            .cloned()
            .context("missing explicit test shares")?,
    )?;
    ensure!(
        shares.iter().any(|share| share.writable) && shares.iter().any(|share| !share.writable),
        "fixture must include both explicitly read-only and writable shares"
    );
    let mut prefixes = Vec::new();
    for share in shares {
        ensure!(
            &share.tenant == tenant,
            "test mount grant belongs to a different tenant"
        );
        let path = share.directory.canonicalize()?;
        ensure!(
            path == share.directory && path.parent() == Some(root.as_path()) && path.is_dir(),
            "test mount must be an exact canonical child directory of the private fixture root"
        );
        prefixes.push(path.to_str().context("test mount path is not UTF-8")?.to_owned());
    }
    prefixes.sort();
    ensure!(
        prefixes.windows(2).all(|pair| pair[0] != pair[1]),
        "duplicate host mount test grant"
    );
    let policy = HostMountPolicyFixture {
        path_prefixes: prefixes,
    };
    let bucket = async_nats::jetstream::new(client.clone())
        .get_key_value("sandbox-host-mount-allowlist")
        .await?;
    bucket
        .put(tenant_kv_key(tenant), serde_json::to_vec(&policy)?.into())
        .await?;
    Ok(())
}

pub(super) fn publish_custody(name: &str, value: &Value) -> Result<()> {
    let supplied = PathBuf::from(
        SystemEnv
            .var_os("TROGON_SANDBOX_TEST_CUSTODY_ROOT")
            .context("missing private test custody directory")?,
    );
    let root = supplied.canonicalize()?;
    ensure!(
        root == supplied && root.is_dir(),
        "test custody directory must be canonical"
    );
    match SystemEnv.var_os("TROGON_SANDBOX_TEST_HOST_MOUNT_ROOT") {
        Some(mounts) => {
            let mounts = PathBuf::from(mounts).canonicalize()?;
            ensure!(
                !root.starts_with(mounts),
                "custody records must not be inside a guest-granted mount root"
            );
        }
        None if SystemEnv.var_os("TROGON_SANDBOX_TEST_HOST_MOUNTS").as_deref() == Some(OsStr::new("1")) => {
            anyhow::bail!("missing private host mount fixture root")
        }
        None => {}
    }
    publish_custody_at(&root, name, value)
}

fn publish_custody_at(root: &std::path::Path, name: &str, value: &Value) -> Result<()> {
    let mut pending = tempfile::NamedTempFile::new_in(root)?;
    serde_json::to_writer(pending.as_file_mut(), value)?;
    pending.as_file().sync_all()?;
    pending.persist_noclobber(root.join(name))?;
    Ok(())
}

pub async fn capture_custody(server: &trogon_nats::test_support::JetStreamTestServer) -> Result<()> {
    if SystemEnv.var_os("TROGON_SANDBOX_TEST_HOST_MOUNTS").as_deref() != Some(OsStr::new("1"))
        && SystemEnv.var_os("TROGON_SANDBOX_TEST_CUSTODY_ROOT").is_none()
    {
        return Ok(());
    }
    let report = server.failure_diagnostics().await;
    ensure!(report.len() <= 131_072, "oversized NATS fixture ownership report");
    publish_custody(
        "nats-custody.json",
        &serde_json::json!({
            "schema":"native-public-nats-custody-v1", "harness_pid":std::process::id(), "selected_fixture_report":report
        }),
    )
}

/// Host-mount negative controls and `darwin-cold.mjs` both require exact mount-readiness custody.
pub fn readiness_custody_required(probe: &Path, host_mounts: bool) -> bool {
    if probe.file_name() == Some(OsStr::new("darwin-cold.mjs")) {
        return true;
    }
    host_mounts
}

pub fn ensure_mount_readiness_capacity(
    current_leases: u32,
    max_concurrent_leases: u32,
    require_capacity_three: bool,
) -> Result<()> {
    ensure!(
        current_leases == 0,
        "mount readiness requires an exact fresh free-worker heartbeat"
    );
    if require_capacity_three {
        ensure!(
            max_concurrent_leases == 3,
            "cold snapshot readiness requires capacity three"
        );
    } else {
        ensure!(
            max_concurrent_leases > 0,
            "mount escalation negative control requires an exact fresh free-worker heartbeat"
        );
    }
    Ok(())
}

pub fn capture_ready(heartbeat: &WorkerHeartbeat) -> Result<()> {
    publish_custody(
        "mount-readiness.json",
        &serde_json::json!({
            "schema":"native-public-mount-readiness-v1", "harness_pid":std::process::id(),
            "worker_id":heartbeat.worker_id, "current_leases":heartbeat.capacity.current_leases,
            "max_concurrent_leases":heartbeat.capacity.max_concurrent_leases, "emitted_at":heartbeat.emitted_at
        }),
    )
}

/// Validate a free-worker heartbeat and publish the custody record `darwin-cold.mjs` reads.
pub fn publish_validated_readiness(
    heartbeat: &WorkerHeartbeat,
    worker: &WorkerId,
    require_capacity_three: bool,
) -> Result<()> {
    ensure!(
        &heartbeat.worker_id == worker,
        "mount readiness requires an exact fresh free-worker heartbeat"
    );
    ensure_mount_readiness_capacity(
        heartbeat.capacity.current_leases,
        heartbeat.capacity.max_concurrent_leases,
        require_capacity_three,
    )?;
    capture_ready(heartbeat)
}

#[cfg(test)]
#[path = "host_mount_fixture/tests.rs"]
mod regression_tests;
