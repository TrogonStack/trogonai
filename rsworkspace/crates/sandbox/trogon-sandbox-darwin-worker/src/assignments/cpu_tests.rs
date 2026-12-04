use super::*;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use trogon_sandbox_contract::{Digest, LeaseEpoch, WorkerId};
use trogon_sandbox_darwin_runtime::{CpuStop, digest_boot_file};
use trogon_sandbox_protocol::terminal_receipt::{TerminalQuery, TerminalReason, TerminalSigner};

#[tokio::test]
async fn cpu_stop_during_startup_is_retained_across_exactly_once_cleanup_and_restart() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let dir = scratch.path();
    let host = dir.join("host");
    fs::write(
        &host,
        r#"#!/bin/sh
if [ "$1" = "--doctor" ]; then
  printf '%s\n' '{"available":true,"backend":"wasmtime","guest_arch":"arm64","live_mount":false,"cold_disk_snapshot":false}'
  exit 0
fi
while :; do :; done
"#,
    )?;
    fs::set_permissions(&host, fs::Permissions::from_mode(0o700))?;
    for name in ["kernel", "initrd", "module"] {
        fs::write(dir.join(name), name)?;
    }
    fs::write(
        dir.join("disk"),
        serde_json::to_vec(&json!({"totalBytes":4 * (1 << 20)}))?,
    )?;
    let artifact =
        |name: &str| -> Result<Value> { Ok(json!({"path":name,"digest":digest_boot_file(&dir.join(name))?})) };
    let image = json!({"registry":"","repository":"synthetic","digest":Digest::from_sha256([1;32])});
    let manifest = dir.join("manifest.json");
    fs::write(
        &manifest,
        serde_json::to_vec(&json!({
            "image":image,"host":artifact("host")?,"kernel":artifact("kernel")?,"initrd":artifact("initrd")?,
            "disk":artifact("disk")?,"module":artifact("module")?,"packed_disk_digest":Digest::from_sha256([2;32]),
            "boot_args":"","max_memory_mib":64,"max_cpus":1,"startup_seconds":30
        }))?,
    )?;
    let runtime = DarwinRuntime::from_manifest(&manifest, dir).await?;
    runtime.preflight().await?;
    let worker = WorkerId::new("synthetic-worker")?;
    let ledger_path = dir.join("dispatch.db");
    let ledger = Arc::new(AttemptLedger::open(
        &ledger_path,
        ProviderKind::DarwinVm,
        Some(worker.clone()),
    )?);
    let key_file = tempfile::NamedTempFile::new_in(dir)?;
    let (seed, _) = trogon_sandbox_protocol::DispatchSigner::generate_keypair_b64();
    serde_json::to_writer(
        key_file.as_file(),
        &json!({"deployment":"synthetic-worker","seed":seed}),
    )?;
    let signer = TerminalSigner::load(key_file.path())?;
    let guest = runtime.guest();
    let state = Assignments::new(runtime, ledger.clone(), NonZeroU16::MIN, Some(signer), None);
    let dispatch: ProviderDispatchPayload = serde_json::from_value(json!({
        "lease_id":"startup-cpu","target":{"worker_id":worker,"attempt_id":"startup-cpu","epoch":LeaseEpoch::FIRST},
        "request":{"tenant":"startup-cpu","provider_pref":["darwin_vm"],"persistent":false,
        "ttl_seconds":60,"idempotency_key":"startup-cpu","spec":{
            "image":{"kind":"registry","reference":image},"workspace":{"empty":{}},"env":{},
            "platform":{"guest":guest},"cpu_seconds":1,"memory_mib":64,"disk_mib":4,"network_policy":"deny_all"
        }}
    }))?;
    let query = TerminalQuery {
        tenant: dispatch.request.tenant.clone(),
        identity: LeaseAttemptIdentity {
            provider: ProviderKind::DarwinVm,
            lease_id: dispatch.lease_id.clone(),
            target: dispatch.target.clone().context("missing synthetic target")?,
        },
    };
    let error = tokio::time::timeout(Duration::from_secs(40), state.launch(dispatch))
        .await?
        .err()
        .context("busy synthetic startup unexpectedly succeeded")?;
    ensure!(
        error.downcast_ref::<CpuStop>() == Some(&CpuStop::Exhausted),
        "typed CPU startup reason lost: {error:#}"
    );
    ensure!(state.active.lock().await.is_empty());
    ensure!(state.capacity.available_permits() == 1);
    ensure!(
        ledger.terminal_reason(&query).await?.is_none(),
        "uncleaned attempt exposed terminal receipt"
    );
    let cleanup = ProviderCleanupRequest {
        identity: query.identity.clone(),
        intent: CancelIntent::Release,
    };
    for _ in 0..2 {
        ensure!(matches!(
            state.cleanup(&cleanup, Some(&query.tenant)).await,
            ProviderCleanupResponse::Cleaned { .. }
        ));
        ensure!(ledger.terminal_reason(&query).await? == Some(TerminalReason::CpuExhausted));
        ensure!(state.capacity.available_permits() == 1);
    }
    drop(state);
    drop(ledger);
    let recovered = AttemptLedger::open(&ledger_path, ProviderKind::DarwinVm, Some(worker))?;
    ensure!(recovered.terminal_reason(&query).await? == Some(TerminalReason::CpuExhausted));
    Ok(())
}
