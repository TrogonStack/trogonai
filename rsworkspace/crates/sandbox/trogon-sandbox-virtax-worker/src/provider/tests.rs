use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use serde_json::json;
use trogon_sandbox_contract::{DispatchAttemptId, LeaseEpoch, LeaseError, NetworkPolicy, SandboxSpec};

use super::*;

fn worker(state: &Path) -> anyhow::Result<Provider> {
    let vx_path = state.join("vx");
    fs::write(
        &vx_path,
        r#"#!/bin/sh
cd "${0%/*}" || exit 2
echo "$1 $2 $3" >> calls
case "$1 $2" in
  "disk from-image") echo '{"id":"dsk_1"}' ;;
  "machine list")
    if test -f unknown; then echo '{"machines":[{"id":"mch_2"}]}'; else echo '{"machines":[]}'; fi ;;
  "disk list") echo '{"disks":[]}' ;;
  "disk get") if test -f gone; then exit 3; fi ;;
  "disk wait") exit 0 ;;
  "machine create")
    if test -f refused; then exit 5; fi
    if test -f unknown; then exit 7; fi
    echo '{"id":"mch_2"}' ;;
  "machine wait") if test -f boot-failed; then exit 4; fi ;;
  "machine exec")
    if test -f lost; then exit 125; fi
    if test -f slow; then exec /bin/sleep 10; fi
    echo '{"output":"aGk="}'
    echo '{"exited":{"code":0}}' ;;
  "machine stop") exit 0 ;;
  "machine remove") if test -f busy; then exit 4; fi ;;
  "disk remove") exit 0 ;;
  *) exit 2 ;;
esac
"#,
    )?;
    fs::set_permissions(&vx_path, fs::Permissions::from_mode(0o700))?;
    let api = "https://api.virtax.example".to_owned();
    let vx = Vx::new(vx_path.clone(), api.clone(), "fixture".to_owned())?;
    Provider::new(
        vx,
        VirtaxConfig {
            api,
            profiles: Default::default(),
            vx_path,
            image: "example.org/tools:stable".to_owned(),
            cpus: 1,
            memory_mib: 512,
            state_dir: state.to_owned(),
            max_leases: 1,
            worker_id: None,
        },
    )
}

fn dispatch(provider: &Provider) -> anyhow::Result<ProviderDispatchPayload> {
    Ok(serde_json::from_value(json!({
        "lease_id": "lease-virtax",
        "target": {
            "worker_id": provider.ledger.worker_id(),
            "attempt_id": "attempt-virtax",
            "epoch": 7
        },
        "request": {
            "tenant": "tenant-virtax",
            "provider_pref": ["virtax"],
            "ttl_seconds": 60,
            "idempotency_key": "request-virtax",
            "persistent": false,
            "spec": {
                "image": { "kind": "registry", "reference": { "registry": "example.org", "repository": "tools", "tag":"stable" } },
                "workspace": {"empty": {}},
                "env": {},
                "cpu_seconds": 60,
                "network_policy": "deny_all",
                "memory_mib": 512
            }
        }
    }))?)
}

fn command() -> anyhow::Result<RunCommandRequest> {
    Ok(serde_json::from_value(json!({
        "lease_id": "lease-virtax",
        "command": ["printf", "hi"],
        "timeout_seconds": 10
    }))?)
}

fn scope(provider: &Provider) -> anyhow::Result<VerbScope> {
    Ok(VerbScope {
        tenant: TenantId::new("tenant-virtax")?,
        lease_id: LeaseId::new("lease-virtax"),
        worker_id: Some(provider.ledger.worker_id().clone()),
        attempt_id: Some(DispatchAttemptId::new("attempt-virtax")?),
        epoch: Some(LeaseEpoch::new(7)?),
    })
}

#[tokio::test]
async fn replays_receipt_fences_commands_and_cleans_in_dependency_order() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let provider = worker(tmp.path())?;
    let request = dispatch(&provider)?;
    let receipt = provider.dispatch(request.clone()).await?;
    assert_eq!(receipt.sandbox_id.as_str(), "mch_2");
    assert_eq!(provider.dispatch(request.clone()).await?, receipt);
    assert_eq!(provider.capacity_used().await?, 1);
    let scope = scope(&provider)?;
    let mut stale = scope.clone();
    stale.epoch = Some(LeaseEpoch::FIRST);
    let command = command()?;
    assert!(matches!(
        provider.run(&command, &stale).await,
        Err(ProviderError::Unauthorized)
    ));
    let other = TenantId::new("other")?;
    let foreign = VerbScope {
        tenant: other.clone(),
        ..scope.clone()
    };
    assert!(matches!(
        provider.run(&command, &foreign).await,
        Err(ProviderError::Unauthorized)
    ));
    let cleanup = ProviderCleanupRequest {
        identity: LeaseAttemptIdentity {
            lease_id: request.lease_id.clone(),
            provider: PROVIDER,
            target: request
                .target
                .clone()
                .ok_or_else(|| anyhow::anyhow!("missing target"))?,
        },
        intent: CancelIntent::Release,
    };
    assert!(matches!(
        provider.cleanup(&cleanup, Some(&other)).await,
        ProviderCleanupResponse::Failed { .. }
    ));
    assert_eq!(provider.run(&command, &scope).await?.stdout, b"hi");
    for _ in 0..2 {
        assert!(matches!(
            provider.cleanup(&cleanup, Some(&scope.tenant)).await,
            ProviderCleanupResponse::Cleaned { .. }
        ));
    }
    assert!(provider.dispatch(request).await.is_err());
    assert_eq!(provider.capacity_used().await?, 0);
    assert_eq!(
        fs::read_to_string(tmp.path().join("calls"))?,
        "disk from-image example.org/tools:stable\ndisk wait dsk_1\nmachine create dsk_1\nmachine wait mch_2\nmachine exec mch_2\nmachine stop mch_2\nmachine remove mch_2\ndisk remove dsk_1\n"
    );
    Ok(())
}

#[tokio::test]
async fn refuses_unsupported_requests_before_allocating() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let provider = worker(tmp.path())?;
    let mut request = dispatch(&provider)?;
    request.request.provider_pref.clear();
    assert!(provider.dispatch(request).await.is_err());
    let mut request = dispatch(&provider)?;
    request.target = None;
    assert!(provider.dispatch(request).await.is_err());
    let mut request = dispatch(&provider)?;
    let mut spec = request.request.spec.into_parts();
    spec.network_policy = Some(NetworkPolicy::AllowAll);
    request.request.spec = SandboxSpec::new(spec)?;
    assert!(provider.dispatch(request).await.is_err());
    let mut request = dispatch(&provider)?;
    let mut spec = request.request.spec.into_parts();
    spec.vcpu_millis = Some(2000);
    request.request.spec = SandboxSpec::new(spec)?;
    assert!(provider.dispatch(request).await.is_err());
    assert!(!tmp.path().join("calls").exists());
    assert!(provider.ledger.try_states().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_lease_asking_for_a_vault_binding_is_refused_before_allocating() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let provider = worker(tmp.path())?;
    let mut request = dispatch(&provider)?;
    let mut spec = serde_json::to_value(&request.request.spec)?;
    spec["vault_binding"] = json!({"session_id": "session-value-under-test", "inject_hosts": ["api.example.com"]});
    spec["network_policy"] =
        json!({"user_defined": {"rules": [{"domain": "api.example.com"}], "allow_ranges": [], "deny_ranges": []}});
    request.request.spec = serde_json::from_value(spec)?;
    let lease = request.lease_id.clone();
    let Err(error) = provider.dispatch(request).await else {
        anyhow::bail!("the vault binding was ignored");
    };
    assert!(
        matches!(&error, ProviderError::VaultBindingUnsupported(refused) if refused.provider() == PROVIDER),
        "{error}"
    );
    let denial = error.denial(&lease);
    assert!(matches!(denial, LeaseError::InvalidSpec { .. }), "{denial}");
    assert!(!format!("{error} {error:?} {denial}").contains("session-value-under-test"));
    assert!(!tmp.path().join("calls").exists());
    assert!(provider.ledger.try_states().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn refused_machine_leaves_only_a_disk_to_remove() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let provider = worker(tmp.path())?;
    fs::write(tmp.path().join("refused"), "")?;
    assert!(provider.dispatch(dispatch(&provider)?).await.is_err());
    assert_eq!(provider.capacity_used().await?, 0);
    let calls = fs::read_to_string(tmp.path().join("calls"))?;
    assert!(calls.ends_with("machine create dsk_1\ndisk remove dsk_1\n"));
    Ok(())
}

#[tokio::test]
async fn lost_machine_reply_blocks_recovery_and_never_retries_create() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let provider = worker(tmp.path())?;
    fs::write(tmp.path().join("unknown"), "")?;
    let request = dispatch(&provider)?;
    assert!(provider.dispatch(request.clone()).await.is_err());
    assert_eq!(provider.capacity_used().await?, 1);
    drop(provider);
    let provider = worker(tmp.path())?;
    assert!(!provider.drain().await?);
    assert!(provider.dispatch(request).await.is_err());
    let calls = fs::read_to_string(tmp.path().join("calls"))?;
    assert_eq!(calls.matches("machine create").count(), 1);
    assert!(!calls.contains("remove"));
    Ok(())
}

#[tokio::test]
async fn failed_boot_with_busy_machine_recovers_before_deleting_disk() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let provider = worker(tmp.path())?;
    fs::write(tmp.path().join("boot-failed"), "")?;
    fs::write(tmp.path().join("busy"), "")?;
    assert!(provider.dispatch(dispatch(&provider)?).await.is_err());
    assert_eq!(provider.capacity_used().await?, 1);
    assert!(!fs::read_to_string(tmp.path().join("calls"))?.contains("disk remove"));
    drop(provider);
    fs::remove_file(tmp.path().join("busy"))?;
    let provider = worker(tmp.path())?;
    assert!(provider.drain().await?);
    assert_eq!(provider.capacity_used().await?, 0);
    assert!(fs::read_to_string(tmp.path().join("calls"))?.ends_with("machine remove mch_2\ndisk remove dsk_1\n"));
    Ok(())
}

#[tokio::test]
async fn lost_exec_receipt_retires_the_machine() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let provider = worker(tmp.path())?;
    provider.dispatch(dispatch(&provider)?).await?;
    fs::write(tmp.path().join("lost"), "")?;
    let command = command()?;
    let scope = scope(&provider)?;
    assert!(provider.run(&command, &scope).await.is_err());
    assert!(provider.run(&command, &scope).await.is_err());
    assert_eq!(provider.capacity_used().await?, 0);
    assert_eq!(
        fs::read_to_string(tmp.path().join("calls"))?
            .matches("machine exec")
            .count(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn timeout_retires_machine_even_if_removal_has_to_be_retried() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let provider = worker(tmp.path())?;
    provider.dispatch(dispatch(&provider)?).await?;
    fs::write(tmp.path().join("slow"), "")?;
    fs::write(tmp.path().join("busy"), "")?;
    let mut command = command()?;
    command.timeout_seconds = 1;
    let scope = scope(&provider)?;
    assert!(provider.run(&command, &scope).await?.timed_out.is_timed_out());
    assert!(!provider.holds(&scope.lease_id).await?);
    assert!(matches!(
        provider.run(&command, &scope).await,
        Err(ProviderError::NotHeld)
    ));
    assert_eq!(provider.capacity_used().await?, 1);
    fs::remove_file(tmp.path().join("busy"))?;
    assert!(provider.drain().await?);
    Ok(())
}

#[tokio::test]
async fn recovery_requires_the_original_cluster_before_removing_a_ready_machine() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let provider = worker(tmp.path())?;
    let request = dispatch(&provider)?;
    provider.dispatch(request.clone()).await?;
    drop(provider);
    let mut provider = worker(tmp.path())?;
    provider.config.api = "https://other.example.org".to_owned();
    assert!(!provider.drain().await?);
    assert!(!fs::read_to_string(tmp.path().join("calls"))?.contains("remove"));
    drop(provider);
    let provider = worker(tmp.path())?;
    assert!(provider.drain().await?);
    assert!(provider.dispatch(request).await.is_err());
    assert_eq!(provider.capacity_used().await?, 0);
    Ok(())
}

#[tokio::test]
async fn reconciliation_requires_both_label_checks_and_the_known_disk_to_be_absent() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let provider = worker(tmp.path())?;
    fs::write(tmp.path().join("unknown"), "")?;
    let request = dispatch(&provider)?;
    assert!(provider.dispatch(request).await.is_err());
    drop(provider);
    let confirm = || async {
        let config = worker(tmp.path())?.config;
        confirm_absent(config, "fixture".to_owned(), DispatchAttemptId::new("attempt-virtax")?).await
    };
    assert!(confirm().await.is_err());
    fs::remove_file(tmp.path().join("unknown"))?;
    assert!(confirm().await.is_err());
    fs::write(tmp.path().join("gone"), "")?;
    confirm().await?;
    assert_eq!(worker(tmp.path())?.capacity_used().await?, 0);
    assert!(!fs::read_to_string(tmp.path().join("calls"))?.contains("remove"));
    Ok(())
}

#[tokio::test]
async fn unknown_native_key_is_named_before_any_backend_allocation() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let provider = worker(tmp.path())?;
    let mut request = dispatch(&provider)?;
    request.request.native = Some(json!({"virtax":{"conformance_unknown_option":true}}));
    assert!(
        matches!(provider.dispatch(request).await, Err(ProviderError::Native(error))
        if error.reason().contains("conformance_unknown_option"))
    );
    assert!(!tmp.path().join("calls").exists());
    assert_eq!(provider.capacity_used().await?, 0);
    Ok(())
}
