use super::*;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use trogon_sandbox_contract::{Digest, LeaseEpoch, WorkerId};
use trogon_sandbox_darwin_runtime::digest_boot_file;

struct Rig {
    _scratch: tempfile::TempDir,
    state: Arc<Assignments>,
    ledger: Arc<AttemptLedger>,
    worker: WorkerId,
    image: Value,
    guest: Value,
}

async fn rig() -> Result<Rig> {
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
exit 0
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
    let worker = WorkerId::new("synthetic-worker")?;
    let ledger = Arc::new(AttemptLedger::open(
        dir.join("dispatch.db"),
        ProviderKind::DarwinVm,
        Some(worker.clone()),
    )?);
    let guest = serde_json::to_value(runtime.guest())?;
    let state = Assignments::new(runtime, ledger.clone(), NonZeroU16::MIN, None, None);
    Ok(Rig {
        _scratch: scratch,
        state,
        ledger,
        worker,
        image,
        guest,
    })
}

fn dispatch(rig: &Rig, binding: Value) -> Result<ProviderDispatchPayload> {
    Ok(serde_json::from_value(json!({
        "lease_id":"vault","target":{"worker_id":rig.worker,"attempt_id":"vault","epoch":LeaseEpoch::FIRST},
        "request":{"tenant":"vault","provider_pref":["darwin_vm"],"persistent":false,
        "ttl_seconds":60,"idempotency_key":"vault","spec":{
            "image":{"kind":"registry","reference":rig.image},"workspace":{"empty":{}},"vault_binding":binding,
            "platform":{"guest":rig.guest},"cpu_seconds":1,"memory_mib":64,"disk_mib":4,"network_policy":{"user_defined": {"rules": [{"domain":"api.example.com"}], "allow_ranges": [], "deny_ranges": []}}
        }}
    }))?)
}

#[tokio::test]
async fn a_vault_binding_lease_is_refused_before_the_attempt_is_recorded_or_launched() -> Result<()> {
    let rig = rig().await?;
    let payload = dispatch(
        &rig,
        json!({"session_id": "session-1", "inject_hosts": ["api.example.com"]}),
    )?;
    let error = rig
        .state
        .launch(payload)
        .await
        .err()
        .context("a vault binding lease was accepted")?;
    ensure!(
        error
            .downcast_ref::<trogon_sandbox_protocol::VaultBindingUnsupportedError>()
            .is_some(),
        "unexpected refusal: {error:#}"
    );
    ensure!(!format!("{error:#}").contains("session-1"));
    ensure!(rig.state.active.lock().await.is_empty());
    ensure!(rig.state.capacity.available_permits() == 1);
    ensure!(
        rig.ledger.try_states().await?.is_empty(),
        "the refused attempt was recorded"
    );
    Ok(())
}

#[tokio::test]
async fn a_lease_without_a_vault_binding_is_not_refused_by_the_guard() -> Result<()> {
    let rig = rig().await?;
    let payload = dispatch(&rig, Value::Null)?;
    trogon_sandbox_protocol::reject_unsupported_vault_binding(&payload.request.spec, &rig.state.heartbeat().profile)?;
    Ok(())
}
