use std::path::PathBuf;
use trogon_std::env::{ReadEnv as _, SystemEnv};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use trogon_sandbox_contract::{ProviderDispatchPayload, RunCommandRequest, RunCommandResponse, TenantId, WorkerId};
use trogon_sandbox_darwin_runtime::{DarwinLease, DarwinRuntime};

#[tokio::test]
#[ignore = "needs Apple silicon, an entitled VM host and a flush-capable guest with cold_disk_snapshots: set TROGON_DARWIN_MANIFEST and use --ignored"]
async fn operator_guest_cold_fork() -> Result<()> {
    let path = PathBuf::from(
        SystemEnv
            .var_os("TROGON_DARWIN_MANIFEST")
            .context("missing TROGON_DARWIN_MANIFEST")?,
    );
    let manifest: Value = serde_json::from_reader(std::fs::File::open(&path)?)?;
    let state = tempfile::tempdir()?;
    let runtime = DarwinRuntime::from_manifest(&path, state.path()).await?;
    ensure!(
        runtime.supports_cold_snapshots(),
        "manifest must enable native cold disk snapshots"
    );
    let dispatch = |lease: &str, tenant: &str, image: Value| -> Result<ProviderDispatchPayload> {
        Ok(serde_json::from_value(json!({
            "lease_id":lease,
            "target":{"worker_id":"apple-proof","attempt_id":lease,"epoch":1},
            "request":{"tenant":tenant,"provider_pref":["darwin_vm"],"ttl_seconds":600,"idempotency_key":lease,"persistent":false,
                "spec":{"image":image,"workspace":{"empty":{}},"platform":{"guest":runtime.guest()},
                    "cpu_seconds":120,"memory_mib":manifest["max_memory_mib"],"network_policy":"deny_all","working_dir":"/tmp"}}
        }))?)
    };
    let owner = "sandbox-conformance";
    let original = dispatch(
        "parent",
        owner,
        json!({"kind":"registry","reference":manifest["image"]}),
    )?;
    let mut parent = runtime.launch(&original).await?;
    command(&parent, "parent", "echo captured > /var/tmp/cold-fork-marker").await?;

    let sleeper: RunCommandRequest = serde_json::from_value(json!({"lease_id":"parent","cwd":"/",
        "command":["/bin/sh","-c","sleep 5"],"timeout_seconds":15,"detached":true}))?;
    ensure!(matches!(
        parent.control().exec(&sleeper).await?,
        RunCommandResponse::Started(_)
    ));
    ensure!(
        parent.snapshot("busy").await.is_err(),
        "capture accepted an active detached command"
    );
    tokio::time::sleep(std::time::Duration::from_secs(6)).await;

    let receipt = parent.snapshot("checkpoint").await?;
    ensure!(
        parent.snapshot("checkpoint").await? == receipt,
        "capture retry changed receipt"
    );
    if manifest["cold_disk_snapshots"]["max_snapshots_per_tenant"] == 1 {
        ensure!(
            parent.snapshot("over-quota").await.is_err(),
            "accepted a second retained snapshot"
        );
    }
    let image = json!({"kind":"native_snapshot","reference":receipt.reference});
    let foreign = dispatch("foreign", "other-tenant", image.clone())?;
    ensure!(
        runtime.launch(&foreign).await.is_err(),
        "foreign snapshot restore succeeded"
    );
    command(&parent, "parent", "echo parent > /var/tmp/cold-fork-marker").await?;

    let mut child = runtime.launch(&dispatch("child", owner, image.clone())?).await?;
    ensure!(command(&child, "child", "cat /var/tmp/cold-fork-marker").await? == b"captured\n");
    command(&child, "child", "echo child > /var/tmp/cold-fork-marker").await?;
    ensure!(command(&parent, "parent", "cat /var/tmp/cold-fork-marker").await? == b"parent\n");
    let worker = WorkerId::new("apple-proof")?;
    ensure!(
        !runtime
            .delete_snapshot(&TenantId::new("other-tenant")?, &receipt.reference, &worker)
            .await?
    );
    ensure!(
        runtime
            .delete_snapshot(&TenantId::new(owner)?, &receipt.reference, &worker)
            .await?
    );
    ensure!(
        runtime
            .launch(&dispatch("deleted", owner, image.clone())?)
            .await
            .is_err()
    );
    let replacement = parent.snapshot("checkpoint").await?;
    ensure!(replacement.reference.id != receipt.reference.id);
    ensure!(runtime.launch(&dispatch("stale", owner, image)?).await.is_err());
    ensure!(
        !runtime
            .delete_snapshot(&TenantId::new(owner)?, &receipt.reference, &worker)
            .await?
    );
    ensure!(
        runtime
            .delete_snapshot(&TenantId::new(owner)?, &replacement.reference, &worker)
            .await?
    );
    ensure!(command(&child, "child", "cat /var/tmp/cold-fork-marker").await? == b"child\n");
    child.stop().await?;
    parent.stop().await?;
    runtime.recover().await?;
    Ok(())
}

async fn command(lease: &DarwinLease, id: &str, script: &str) -> Result<Vec<u8>> {
    let req = serde_json::from_value(
        json!({"lease_id":id,"cwd":"/","command":["/bin/sh","-ec",script],"timeout_seconds":20}),
    )?;
    match lease.control().exec(&req).await? {
        RunCommandResponse::Completed(output) if output.exit_code == 0 => Ok(output.stdout),
        other => anyhow::bail!("guest command failed: {other:?}"),
    }
}
