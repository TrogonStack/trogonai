//! The dispatch ledger and the VM custody journal agree across retries, restarts and lease-id reuse.
mod fake_cluster;
mod provider_support;
mod support;

use provider_support::{Harness, guest_request, lease, registry_request};
use std::cell::Cell;
use std::path::Path;
use support::{Boxed, TestResult};
use tempfile::tempdir;
use trogon_sandbox_contract::{
    CancelIntent, DispatchAttemptId, DispatchTarget, GuestArchitecture, LeaseAttemptIdentity, LeaseEpoch,
    ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind, TenantId,
};
use trogon_sandbox_kubevirt_worker::{KubeVirtDispatch, WorkerProvider};
use trogon_sandbox_protocol::{NoopLifecycleEmitter, Provider, ProviderError};

fn open(mut h: Harness, dir: &Path) -> Boxed<Harness> {
    h.provider = h.provider.with_dispatch_ledger(&dir.join("dispatch.sqlite"))?;
    Ok(h)
}

fn endpoint(h: &Harness) -> Boxed<KubeVirtDispatch<'_>> {
    h.provider
        .targeted_dispatch()
        .ok_or_else(|| "no dispatch ledger".into())
}

fn dispatch(h: &Harness, attempt: &str) -> Boxed<ProviderDispatchPayload> {
    Ok(ProviderDispatchPayload {
        lease_id: lease(),
        request: registry_request()?,
        correlation_id: None,
        resolved_drives: vec![],
        target: Some(DispatchTarget {
            worker_id: h.provider.worker_id().clone(),
            attempt_id: DispatchAttemptId::new(attempt)?,
            epoch: Some(LeaseEpoch::FIRST),
        }),
    })
}

fn cleanup(dispatch: &ProviderDispatchPayload) -> Boxed<ProviderCleanupRequest> {
    Ok(ProviderCleanupRequest {
        identity: LeaseAttemptIdentity {
            lease_id: dispatch.lease_id.clone(),
            provider: ProviderKind::KubeVirt,
            target: dispatch.target.clone().ok_or("no target")?,
        },
        intent: CancelIntent::Release,
    })
}

#[tokio::test(start_paused = true)]
async fn ready_replays_after_restart_and_failed_deletion_keeps_capacity_until_cleanup_is_confirmed() -> TestResult {
    let dir = tempdir()?;
    let h = open(Harness::new()?, dir.path())?;
    let payload = dispatch(&h, "attempt-1")?;
    let request = cleanup(&payload)?;
    let first = endpoint(&h)?.lease(&payload, &NoopLifecycleEmitter).await?;
    assert_eq!(first.epoch, Some(LeaseEpoch::FIRST));
    assert_eq!(first.attempt_id.as_ref(), Some(&request.identity.target.attempt_id));

    let h = open(h.restart()?, dir.path())?;
    h.provider.recover_leases().await?;
    assert_eq!(endpoint(&h)?.lease(&payload, &NoopLifecycleEmitter).await?, first);
    assert_eq!(
        h.cluster.count_requests(fake_cluster::Verb::Create, "virtualmachines"),
        1
    );
    let vm = first.sandbox_id.as_str();
    h.cluster.update("virtualmachines", vm, |v| {
        v["metadata"]["finalizers"] = serde_json::json!(["test/hold"])
    });
    let closed = Cell::new(0);
    let tenant = &payload.request.tenant;
    assert!(matches!(
        endpoint(&h)?
            .cleanup(&request, tenant, async { closed.set(closed.get() + 1) })
            .await,
        ProviderCleanupResponse::Failed { .. }
    ));
    assert_eq!(closed.get(), 1);
    assert_eq!(h.provider.current_leases().await, 1);
    let h = open(h.restart()?, dir.path())?;
    h.provider.recover_leases().await?;
    h.cluster.update("virtualmachines", vm, |v| {
        v["metadata"]["finalizers"] = serde_json::json!([])
    });
    for _ in 0..2 {
        assert_eq!(
            endpoint(&h)?
                .cleanup(&request, tenant, async { closed.set(closed.get() + 1) })
                .await,
            ProviderCleanupResponse::Cleaned {
                identity: request.identity.clone(),
                intent: request.intent
            }
        );
    }
    assert_eq!(closed.get(), 2);
    assert!(h.cluster.names("virtualmachines").is_empty());
    assert!(h.cluster.names("datavolumes").is_empty());
    assert_eq!(h.provider.current_leases().await, 0);
    assert!(endpoint(&h)?.lease(&payload, &NoopLifecycleEmitter).await.is_err());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_dispatch_for_another_guest_platform_is_refused_before_a_vm_is_created() -> TestResult {
    for guest in [None, Some(GuestArchitecture::Amd64)] {
        let dir = tempdir()?;
        let h = open(Harness::running(guest)?, dir.path())?;
        let mut payload = dispatch(&h, "attempt-1")?;
        payload.request = guest_request(GuestArchitecture::Arm64)?;
        let refused = endpoint(&h)?.lease(&payload, &NoopLifecycleEmitter).await;
        let error = refused.err().ok_or("leased")?;
        assert!(matches!(error, ProviderError::GuestUnsupported(_)), "{error}");
        for resource in ["virtualmachines", "datavolumes"] {
            assert_eq!(h.cluster.count_requests(fake_cluster::Verb::Create, resource), 0);
        }
        assert_eq!(h.provider.current_leases().await, 0);
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_attempt_that_never_acquired_custody_cannot_end_another_assignment() -> TestResult {
    let dir = tempdir()?;
    let h = open(Harness::new()?, dir.path())?;
    let owner = dispatch(&h, "first")?;
    let denied = dispatch(&h, "second")?;
    endpoint(&h)?.lease(&owner, &NoopLifecycleEmitter).await?;
    assert!(endpoint(&h)?.lease(&denied, &NoopLifecycleEmitter).await.is_err());
    let closed = Cell::new(false);
    let answer = endpoint(&h)?
        .cleanup(&cleanup(&denied)?, &denied.request.tenant, async { closed.set(true) })
        .await;
    assert!(matches!(answer, ProviderCleanupResponse::Failed { .. }), "{answer:?}");
    let wrong_tenant = TenantId::new("different")?;
    let answer = endpoint(&h)?
        .cleanup(&cleanup(&owner)?, &wrong_tenant, async { closed.set(true) })
        .await;
    assert!(matches!(answer, ProviderCleanupResponse::Failed { .. }));
    assert!(!closed.get());
    assert_eq!(h.cluster.names("virtualmachines").len(), 1);
    assert_eq!(h.cluster.count_requests(fake_cluster::Verb::Delete, "datavolumes"), 0);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_late_cleanup_preserves_a_legacy_replacement_with_the_same_vm_name() -> TestResult {
    let dir = tempdir()?;
    let h = open(Harness::new()?, dir.path())?;
    let old = dispatch(&h, "original")?;
    let receipt = endpoint(&h)?.lease(&old, &NoopLifecycleEmitter).await?;
    h.provider.cancel(&lease()).await?;
    let replacement = h.provider.lease(&old.request, &lease()).await?;
    assert_eq!(receipt.sandbox_id, replacement.sandbox_id);
    let h = open(h.restart()?, dir.path())?;
    h.provider.recover_leases().await?;
    assert!(endpoint(&h)?.lease(&old, &NoopLifecycleEmitter).await.is_err());
    let closed = Cell::new(false);
    assert!(matches!(
        endpoint(&h)?
            .cleanup(&cleanup(&old)?, &old.request.tenant, async { closed.set(true) })
            .await,
        ProviderCleanupResponse::Cleaned { .. }
    ));
    assert!(!closed.get());
    assert_eq!(h.provider.current_leases().await, 1);
    assert_eq!(h.cluster.names("datavolumes").len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_misplaced_ledger_leaves_the_custody_directory_reopenable() -> TestResult {
    let h = Harness::new()?;
    let path = h.dir.path().join("dispatch.sqlite");
    assert!(h.provider.with_dispatch_ledger(&path).is_err());
    assert!(!path.exists());
    Harness::over(h.cluster, h.dir, h.backend, h.probe)?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_dispatch_whose_vm_and_disk_are_gone_after_a_restart_is_reported_lost_with_nothing_to_tear_down() -> TestResult
{
    let dir = tempdir()?;
    let h = open(Harness::new()?, dir.path())?;
    let payload = dispatch(&h, "attempt-1")?;
    let receipt = endpoint(&h)?.lease(&payload, &NoopLifecycleEmitter).await?;
    let h = open(h.restart()?, dir.path())?;
    h.cluster.with_store(|store| {
        store.delete("virtualmachines", receipt.sandbox_id.as_str());
        store.delete("datavolumes", "dv-lease-1");
    });
    h.provider.recover_leases().await?;

    let ledger = h.provider.dispatch_ledger().ok_or("no dispatch ledger")?;
    let lost = ledger.lost_leases().await?;
    let request = cleanup(&payload)?;
    assert_eq!(lost.len(), 1);
    assert_eq!(lost[0].identity, request.identity);
    assert!(lost[0].backend_cleaned);
    let answer = endpoint(&h)?.cleanup(&request, &payload.request.tenant, async {}).await;
    assert!(matches!(answer, ProviderCleanupResponse::Cleaned { .. }), "{answer:?}");
    assert_eq!(h.cluster.count_requests(fake_cluster::Verb::Delete, "datavolumes"), 0);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_dispatch_missing_its_vm_after_a_restart_is_reported_lost_with_its_disk_left_for_cleanup() -> TestResult {
    let dir = tempdir()?;
    let h = open(Harness::new()?, dir.path())?;
    let payload = dispatch(&h, "attempt-1")?;
    let receipt = endpoint(&h)?.lease(&payload, &NoopLifecycleEmitter).await?;
    let h = open(h.restart()?, dir.path())?;
    h.cluster.with_store(|store| {
        store.delete("virtualmachines", receipt.sandbox_id.as_str());
    });
    h.provider.recover_leases().await?;

    let ledger = h.provider.dispatch_ledger().ok_or("no dispatch ledger")?;
    let lost = ledger.lost_leases().await?;
    assert_eq!(lost.len(), 1);
    assert!(!lost[0].backend_cleaned);
    let request = cleanup(&payload)?;
    let answer = endpoint(&h)?.cleanup(&request, &payload.request.tenant, async {}).await;
    assert!(matches!(answer, ProviderCleanupResponse::Cleaned { .. }), "{answer:?}");
    assert!(h.cluster.names("datavolumes").is_empty());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_dispatch_held_again_after_a_restart_is_not_reported_lost() -> TestResult {
    let dir = tempdir()?;
    let h = open(Harness::new()?, dir.path())?;
    endpoint(&h)?
        .lease(&dispatch(&h, "attempt-1")?, &NoopLifecycleEmitter)
        .await?;
    let h = open(h.restart()?, dir.path())?;
    h.provider.recover_leases().await?;
    let ledger = h.provider.dispatch_ledger().ok_or("no dispatch ledger")?;
    assert!(ledger.lost_leases().await?.is_empty());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_vault_binding_dispatch_is_refused_before_a_vm_is_created() -> TestResult {
    let dir = tempdir()?;
    let h = open(Harness::new()?, dir.path())?;
    let mut payload = dispatch(&h, "attempt-vault")?;
    let mut parts = provider_support::parts(provider_support::registry_image())?;
    parts.vault_binding = Some(serde_json::from_value(
        serde_json::json!({"session_id": "session-1", "inject_hosts": ["api.example.com"]}),
    )?);
    parts.network_policy = Some(serde_json::from_value(
        serde_json::json!({"user_defined": {"rules": [{"domain":"api.example.com"}], "allow_ranges": [], "deny_ranges": []}}),
    )?);
    payload.request.spec = trogon_sandbox_contract::SandboxSpec::new(parts)?;

    let refused = endpoint(&h)?.lease(&payload, &NoopLifecycleEmitter).await;

    assert!(matches!(
        refused,
        Err(trogon_sandbox_protocol::ProviderError::VaultBindingUnsupported(_))
    ));
    assert_eq!(
        h.cluster.count_requests(fake_cluster::Verb::Create, "virtualmachines"),
        0
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_dispatch_without_a_vault_binding_is_not_refused_by_the_guard() -> TestResult {
    let dir = tempdir()?;
    let h = open(Harness::new()?, dir.path())?;
    let payload = dispatch(&h, "attempt-plain")?;

    endpoint(&h)?.lease(&payload, &NoopLifecycleEmitter).await?;

    assert_eq!(
        h.cluster.count_requests(fake_cluster::Verb::Create, "virtualmachines"),
        1
    );
    Ok(())
}
