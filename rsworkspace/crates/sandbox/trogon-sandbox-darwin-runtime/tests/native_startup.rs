#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, time::Duration};
use trogon_sandbox_contract::{Digest, ProviderDispatchPayload};
use trogon_sandbox_darwin_runtime::{CpuStop, DarwinRuntime, digest_boot_file};

#[tokio::test]
async fn native_readiness_keeps_its_deadline_and_closes_the_owned_host_without_cpu_accounting() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    let host = root.join("host");
    fs::write(
        &host,
        r#"#!/bin/sh
if [ "$1" = "--doctor" ]; then
  printf '%s\n' '{"available":true,"backend":"apple_virtualization","guest_arch":"arm64","live_mount":false,"cold_disk_snapshot":false}'
  exit 0
fi
printf '%s\n' "$$" > "$(dirname "$0")/host.pid"
read ignored
"#,
    )?;
    fs::set_permissions(&host, fs::Permissions::from_mode(0o700))?;
    for name in ["kernel", "initrd"] {
        fs::write(root.join(name), name)?;
    }
    fs::File::create(root.join("disk"))?.set_len(4 * (1 << 20))?;
    let artifact =
        |name: &str| -> Result<Value> { Ok(json!({"path":name,"digest":digest_boot_file(&root.join(name))?})) };
    let image = json!({"registry":"","repository":"synthetic","digest":Digest::from_sha256([1;32])});
    let manifest = root.join("manifest.json");
    fs::write(
        &manifest,
        serde_json::to_vec(&json!({
            "image":image,"host":artifact("host")?,"kernel":artifact("kernel")?,"initrd":artifact("initrd")?,
            "disk":artifact("disk")?,"boot_args":"","max_memory_mib":64,"max_cpus":1,"startup_seconds":1
        }))?,
    )?;
    let runtime = DarwinRuntime::from_manifest(&manifest, root).await?;
    runtime.preflight().await?;
    ensure!(!runtime.enforces_cpu_time_limit());
    let payload: ProviderDispatchPayload = serde_json::from_value(json!({
        "lease_id":"native-startup","request":{"tenant":"native-startup","provider_pref":["darwin_vm"],"persistent":false,
        "ttl_seconds":60,"idempotency_key":"native-startup","spec":{
            "image":{"kind":"registry","reference":image},"workspace":{"empty":{}},"env":{},
            "platform":{"guest":runtime.guest()},"cpu_seconds":1,"memory_mib":64,"disk_mib":4,"network_policy":"deny_all"
        }}
    }))?;
    let error = tokio::time::timeout(Duration::from_secs(8), runtime.launch(&payload))
        .await?
        .err()
        .context("unready native host unexpectedly succeeded")?;
    ensure!(
        error.downcast_ref::<tokio::time::error::Elapsed>().is_some(),
        "native readiness deadline changed"
    );
    ensure!(
        error.downcast_ref::<CpuStop>().is_none(),
        "native acquired Wasm CPU supervision"
    );
    let pid: libc::pid_t = fs::read_to_string(root.join("host.pid"))?.trim().parse()?;
    ensure!(
        unsafe { libc::kill(pid, 0) } == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH),
        "native host survived deadline cleanup"
    );
    let entries = fs::read_dir(root.join("darwin-guests"))?.collect::<std::io::Result<Vec<_>>>()?;
    ensure!(
        entries
            .iter()
            .all(|entry| matches!(entry.file_name().to_str(), Some("worker.lock" | "cold-snapshots"))),
        "native deadline left lease state behind"
    );
    Ok(())
}
