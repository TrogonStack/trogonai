mod support;

use std::sync::Arc;
use std::time::Duration;

use k8s_openapi::api::batch::v1::Job;
use kube::Api;
use kube::api::{Patch, PatchParams};
use serde_json::json;
use support::*;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{LeaseAttemptIdentity, ProviderKind};
use trogon_sandbox_protocol::{AuthorityResourceId, FreezeOutcome, HeldLease, Provider, PurgeOutcome, ThawOutcome};
use trogon_sandbox_providers::K8sMicroVmConfig;

fn identified() -> K8sMicroVmConfig {
    K8sMicroVmConfig::new(NAMESPACE).with_worker_identity("worker-0")
}

/// Marks every Job in the fake cluster as finished, so its lease counts as expired.
fn finish_jobs(world: &World) {
    let mut state = world.cluster.state();
    for ((kind, _), job) in state.objects.iter_mut() {
        if kind == "jobs" {
            job["status"] = json!({"conditions": [{"type": "Complete", "status": "True"}]});
        }
    }
}

fn held(lease: &str, key: &str) -> Boxed<HeldLease> {
    Ok(HeldLease::Provider {
        lease_id: lease_id(lease),
        provider: ProviderKind::K8sMicroVm,
        resource_id: AuthorityResourceId::new(key)?,
    })
}

#[tokio::test]
async fn recovery_adopts_live_leases_and_sweeps_expired_ones() -> TestResult {
    let world = World::start().await?;
    let config = identified();
    let first = world.restarted(config.clone(), false).await?;
    assert_eq!(first.recover_leases().await?.cold, 0);

    first.lease(&lease_request()?, &lease_id("lease-live")).await?;
    let second = world.restarted(config.clone(), false).await?;
    let adopted = second.recover_leases().await?;
    assert_eq!((adopted.cold, adopted.swept), (1, 0));
    assert_eq!(
        second.recover_leases().await?.cold,
        0,
        "a lease already held is not recorded twice"
    );
    assert!(second.holds_lease(&lease_id("lease-live")).await);

    let starting = lease_id("lease-starting");
    first.lease(&lease_request()?, &starting).await?;
    let pod = first.sandbox_for_lease(&starting).await.ok_or("missing starting Pod")?;
    world
        .cluster
        .state()
        .objects
        .get_mut(&("pods".into(), pod))
        .ok_or("missing Pod")?["status"] = json!({"phase": "Pending"});
    assert_eq!(second.recover_leases().await?.cold, 0);
    assert!(!second.holds_lease(&starting).await);

    finish_jobs(&world);
    let third = world.restarted(config.clone(), false).await?;
    world.cluster.state().fail_deletes = 100;
    assert_eq!(third.recover_leases().await?.swept, 0);
    assert!(
        !third.authority_held_leases().await?.is_empty(),
        "failed cleanup stays recorded"
    );
    world.cluster.state().fail_deletes = 0;
    assert_eq!(third.sweep_expired_leases().await?, 2);
    assert!(third.authority_held_leases().await?.is_empty());
    assert!(world.cluster.names("jobs").is_empty());

    let fourth = world.restarted(config, false).await?;
    assert_eq!(fourth.recover_leases().await?.swept, 0);
    Ok(())
}

#[tokio::test]
async fn a_restart_before_the_create_reply_reclaims_the_unstarted_lease() -> TestResult {
    let world = World::start().await?;
    let artifact = seed_snapshot(&world.registry, "snapshots/crash", b"rootfs").await?;
    let request = lease_request_with(json!({
        "image": {"kind": "snapshot", "reference": artifact,
            "parent": {"registry": "registry.example", "repository": "sessions/python", "tag": "1.0"}},
        "network_policy": "deny_all"
    }))?;
    let lease = lease_id("lease-interrupted");
    for collection in ["jobs", "secrets", "networkpolicies"] {
        let first = world.restarted(identified(), false).await?;
        world.cluster.state().hold_create_reply = Some(collection);
        tokio::select! {
            result = first.lease(&request, &lease) => panic!("allocation finished before {collection} reply: {result:?}"),
            found = until(|| !world.cluster.names(collection).is_empty()) => found?,
        }
        drop(first);
        world.cluster.release();

        let job_name = world.cluster.names("jobs").pop().ok_or("missing Job")?;
        let job = world.cluster.object("jobs", &job_name).ok_or("missing Job")?;
        assert_eq!(job["spec"]["suspend"], true);
        assert!(world.cluster.names("pods").is_empty());
        for kind in ["secrets", "networkpolicies"] {
            for name in world.cluster.names(kind) {
                let child = world.cluster.object(kind, &name).ok_or("missing dependent")?;
                assert_eq!(child["metadata"]["ownerReferences"][0]["uid"], job["metadata"]["uid"]);
            }
        }
        let replacement = world.restarted(identified(), false).await?;
        assert_eq!(replacement.recover_leases().await?.swept, 1);
        for kind in ["jobs", "secrets", "networkpolicies", "pods"] {
            assert!(
                world.cluster.names(kind).is_empty(),
                "restart left {kind} after {collection} create"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_live_worker_sweeps_a_job_whose_create_reply_was_lost() -> TestResult {
    let world = World::persisting(identified()).await?;
    let lease = lease_id("lease-no-reply");
    let request = lease_request()?;
    world.cluster.state().lose_job_create_reply = true;
    assert!(world.provider.lease(&request, &lease).await.is_err());
    assert_eq!(world.cluster.names("jobs").len(), 1);
    assert!(world.cluster.names("pods").is_empty());
    world.cluster.state().lose_job_create_reply = false;

    assert_eq!(world.provider.sweep_expired_leases().await?, 1);
    assert!(world.cluster.names("jobs").is_empty());
    assert_eq!(world.provider.sweep_expired_leases().await?, 0);
    world.provider.lease(&request, &lease).await?;
    Ok(())
}

#[tokio::test]
async fn a_sweep_can_finish_while_a_healthy_job_is_preparing() -> TestResult {
    let world = World::persisting(identified()).await?;
    let lease = lease_id("lease-in-progress");
    let request = lease_request()?;
    world.cluster.state().hold_create_reply = Some("jobs");
    let allocation = world.provider.lease(&request, &lease);
    tokio::pin!(allocation);
    tokio::select! {
        result = &mut allocation => panic!("allocation finished before the Job reply: {result:?}"),
        found = until(|| !world.cluster.names("jobs").is_empty()) => found?,
    }
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), world.provider.sweep_expired_leases()).await??,
        0
    );
    assert_eq!(world.cluster.names("jobs").len(), 1);
    world.cluster.release();
    allocation.await?;
    assert_eq!(world.provider.sweep_expired_leases().await?, 0);
    assert!(world.provider.holds_lease(&lease).await);
    Ok(())
}

#[tokio::test]
async fn a_sweep_from_a_stale_job_revision_preserves_the_resumed_job_and_policy() -> TestResult {
    let world = World::persisting(identified()).await?;
    let lease = lease_id("lease-resumed");
    let request = lease_request_with(json!({"network_policy": "deny_all"}))?;
    world.cluster.state().hold_create_reply = Some("networkpolicies");
    tokio::select! {
        result = world.provider.lease(&request, &lease) => panic!("allocation finished before the policy reply: {result:?}"),
        found = until(|| !world.cluster.names("networkpolicies").is_empty()) => found?,
    }
    world.cluster.release();
    let name = world.cluster.names("jobs").pop().ok_or("missing Job")?;
    world.cluster.state().fail_deletes = 1;
    assert!(world.provider.sweep_expired_leases().await.is_err());
    assert_eq!(world.provider.active_lease_count().await, 1);
    let list_count = world.cluster.count_calls("GET", "/jobs");
    world.cluster.state().hold_job_list_reply = true;
    let sweep = world.provider.sweep_expired_leases();
    tokio::pin!(sweep);
    tokio::select! {
        result = &mut sweep => panic!("sweep finished before the inventory reply: {result:?}"),
        listed = until(|| world.cluster.count_calls("GET", "/jobs") > list_count) => listed?,
    }
    let jobs = Api::<Job>::namespaced(world.cluster.client()?, NAMESPACE);
    let resumed = jobs
        .patch(
            &name,
            &PatchParams::default(),
            &Patch::Merge(json!({
                "metadata": {"annotations": {"sandbox.trogon.live/preparing": null}}, "spec": {"suspend": false}
            })),
        )
        .await?;
    world.cluster.state().hold_job_list_reply = false;
    world.cluster.release();
    assert_eq!(sweep.await?, 0);
    assert_eq!(world.provider.active_lease_count().await, 0);
    assert_eq!(jobs.get(&name).await?.metadata.uid, resumed.metadata.uid);
    assert_eq!(world.cluster.names("networkpolicies").len(), 1);
    assert_eq!(world.cluster.names("pods").len(), 1);
    // A later administrative suspension has no preparation marker.
    jobs.patch(
        &name,
        &PatchParams::default(),
        &Patch::Merge(json!({"spec": {"suspend": true}})),
    )
    .await?;
    assert_eq!(world.provider.sweep_expired_leases().await?, 0);
    assert!(jobs.get_opt(&name).await?.is_some());
    Ok(())
}

#[tokio::test]
async fn authority_purge_rechecks_a_failed_preparation_delete() -> TestResult {
    let world = World::persisting(identified()).await?;
    let lease = lease_id("lease-purge-after-resume");
    world.cluster.state().lose_job_create_reply = true;
    assert!(world.provider.lease(&lease_request()?, &lease).await.is_err());
    world.cluster.state().fail_deletes = 1;
    assert!(world.provider.sweep_expired_leases().await.is_err());
    let [entry] = world
        .provider
        .authority_held_leases()
        .await?
        .try_into()
        .map_err(|_| "expected one pending lease")?;

    let name = world.cluster.names("jobs").pop().ok_or("missing Job")?;
    let jobs = Api::<Job>::namespaced(world.cluster.client()?, NAMESPACE);
    let resumed = jobs
        .patch(
            &name,
            &PatchParams::default(),
            &Patch::Merge(json!({"spec": {"suspend": false}})),
        )
        .await?;
    let mut finished = false;
    let outcome = world
        .provider
        .authority_purge(&entry, || async { finished = true })
        .await?;
    assert_eq!(outcome, PurgeOutcome::Stale);
    assert!(!finished);
    assert_eq!(jobs.get(&name).await?.metadata.uid, resumed.metadata.uid);
    assert_eq!(world.cluster.names("pods").len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_cleanup_retry_preserves_every_same_name_replacement() -> TestResult {
    let world = World::persisting(identified()).await?;
    let lease = lease_id("lease-reused");
    let request = lease_request_with(json!({"network_policy": "deny_all"}))?;
    world.provider.lease(&request, &lease).await?;
    let original = world.cluster.state().objects.clone();
    world.cluster.state().acknowledge_without_removing = true;
    assert!(world.provider.cancel(&lease).await.is_err());
    assert_eq!(world.provider.active_lease_count().await, 1);
    {
        // The terminating objects disappear while the original worker is waiting to retry.
        let mut state = world.cluster.state();
        state.objects.clear();
        state.acknowledge_without_removing = false;
    }
    let other = world
        .restarted(K8sMicroVmConfig::new(NAMESPACE).with_worker_identity("worker-1"), true)
        .await?;
    other.lease(&request, &lease).await?;
    let replacements = world.cluster.state().objects.clone();
    assert!(original.keys().eq(replacements.keys()));
    for (key, object) in &original {
        assert_ne!(object["metadata"]["uid"], replacements[key]["metadata"]["uid"]);
    }
    for kind in ["jobs", "pods", "secrets", "networkpolicies"] {
        assert_eq!(world.cluster.names(kind).len(), 1);
    }
    world.provider.sweep_expired_leases().await?;
    assert_eq!(world.provider.active_lease_count().await, 0);
    assert_eq!(world.cluster.state().objects, replacements);
    assert!(other.holds_lease(&lease).await);
    Ok(())
}

#[tokio::test]
async fn sweeping_tears_down_expired_leases_and_pending_cleanup() -> TestResult {
    let world = World::start().await?;
    let provider = world.restarted(identified(), false).await?;
    provider.lease(&lease_request()?, &lease_id("lease-expired")).await?;
    provider.lease(&lease_request()?, &lease_id("lease-fine")).await?;
    assert_eq!(provider.sweep_expired_leases().await?, 0);

    finish_jobs(&world);
    assert_eq!(provider.sweep_expired_leases().await?, 2);
    assert_eq!(provider.active_lease_count().await, 0);
    Ok(())
}

#[tokio::test]
async fn a_failed_delete_does_not_starve_other_expired_leases() -> TestResult {
    let world = World::start().await?;
    let provider = world.restarted(identified(), false).await?;
    for id in ["lease-a", "lease-b"] {
        provider.lease(&lease_request()?, &lease_id(id)).await?;
    }
    finish_jobs(&world);
    world.cluster.state().fail_deletes = 1;
    assert!(provider.sweep_expired_leases().await.is_err());
    assert_eq!(provider.active_lease_count().await, 1);
    provider.sweep_expired_leases().await?;
    assert_eq!(provider.active_lease_count().await, 0);
    assert!(world.cluster.names("jobs").is_empty());
    Ok(())
}

#[tokio::test]
async fn a_failed_inventory_still_retries_confirmed_cleanup_receipts() -> TestResult {
    let world = World::start().await?;
    let provider = world.restarted(identified(), false).await?;
    let lease = lease_id("lease-inventory");
    provider.lease(&lease_request()?, &lease).await?;
    world.cluster.state().fail_deletes = 1;
    assert!(provider.cancel(&lease).await.is_err());
    // Fail listing Jobs, leaving the per-object GET used to confirm each deletion available.
    world.cluster.state().fail_job_listing = true;
    assert!(provider.sweep_expired_leases().await.is_err());
    assert!(world.cluster.names("jobs").is_empty());
    Ok(())
}

#[tokio::test]
async fn the_sweeper_runs_until_cancelled() -> TestResult {
    let world = World::start().await?;
    let provider = world.restarted(identified(), false).await?;
    provider.lease(&lease_request()?, &lease_id("lease-sweep")).await?;
    let cancel = CancellationToken::new();
    Arc::clone(&provider).spawn_lease_sweeper(Duration::from_millis(30), cancel.clone());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(provider.holds_lease(&lease_id("lease-sweep")).await);

    world.cluster.state().fail_reads.push("jobs".into());
    tokio::time::sleep(Duration::from_millis(100)).await;
    world.cluster.state().fail_reads.clear();
    finish_jobs(&world);
    for _ in 0..100 {
        if !provider.holds_lease(&lease_id("lease-sweep")).await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!provider.holds_lease(&lease_id("lease-sweep")).await);
    cancel.cancel();
    Ok(())
}

#[tokio::test]
async fn authority_reports_freezes_and_purges_held_leases() -> TestResult {
    let world = World::start().await?;
    let provider = world.restarted(identified(), false).await?;
    let lease = lease_id("lease-authority");
    provider.lease(&lease_request()?, &lease).await?;
    let [entry] = provider
        .authority_held_leases()
        .await?
        .try_into()
        .map_err(|_| "one lease expected")?;
    let HeldLease::Provider { resource_id, .. } = &entry else {
        return Err("expected a provider resource".into());
    };
    let key = resource_id.as_str().to_string();

    assert_eq!(provider.authority_freeze(&entry).await?, FreezeOutcome::Unsupported);
    assert_eq!(provider.authority_thaw(&entry).await?, ThawOutcome::NoLongerOwned);
    let stale = held("lease-authority", "other")?;
    assert_eq!(provider.authority_freeze(&stale).await?, FreezeOutcome::Stale);
    assert_eq!(provider.authority_thaw(&stale).await?, ThawOutcome::Stale);
    let targeted = HeldLease::Targeted(serde_json::from_value::<LeaseAttemptIdentity>(json!({
        "lease_id": "lease-authority", "provider": "k8s_micro_vm",
        "target": {"worker_id": "worker-0", "attempt_id": "attempt-1"},
    }))?);
    assert_eq!(provider.authority_freeze(&targeted).await?, FreezeOutcome::Stale);
    assert_eq!(
        provider.authority_purge(&targeted, || async {}).await?,
        PurgeOutcome::Stale
    );
    assert_eq!(
        provider.authority_purge(&stale, || async {}).await?,
        PurgeOutcome::Stale
    );
    assert_eq!(
        provider
            .authority_purge(&held("lease-unknown", &key)?, || async {})
            .await?,
        PurgeOutcome::Stale
    );

    let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = finished.clone();
    let purged = provider
        .authority_purge(&entry, || async move {
            flag.store(true, std::sync::atomic::Ordering::SeqCst)
        })
        .await?;
    assert_eq!(purged, PurgeOutcome::Purged);
    assert!(finished.load(std::sync::atomic::Ordering::SeqCst));
    assert!(!provider.holds_lease(&lease).await);
    assert!(world.cluster.names("jobs").is_empty());
    Ok(())
}

#[tokio::test]
async fn authority_purges_leases_kept_for_cleanup() -> TestResult {
    let world = World::start().await?;
    let provider = world.restarted(identified(), false).await?;
    let lease = lease_id("lease-pending");
    {
        let mut state = world.cluster.state();
        state.fail_creates.push("secrets".into());
        state.fail_deletes = 100;
    }
    let artifact = seed_snapshot(&world.registry, "snapshots/p", b"rootfs").await?;
    let request = lease_request_with(
        json!({"image": {"kind": "snapshot", "reference": serde_json::to_value(&artifact)?, "parent": {"registry": "registry.example", "repository": "sessions/python", "tag": "1.0"}}}),
    )?;
    assert!(provider.lease(&request, &lease).await.is_err());
    assert_eq!(provider.active_lease_count().await, 1, "failed cleanup occupies a slot");
    let [entry] = provider
        .authority_held_leases()
        .await?
        .try_into()
        .map_err(|_| "one lease expected")?;
    assert_eq!(provider.authority_freeze(&entry).await?, FreezeOutcome::Unsupported);

    {
        let mut state = world.cluster.state();
        state.fail_creates.clear();
        state.fail_deletes = 0;
    }
    assert_eq!(
        provider.authority_purge(&entry, || async {}).await?,
        PurgeOutcome::Purged
    );
    assert!(provider.authority_held_leases().await?.is_empty());
    assert_eq!(provider.active_lease_count().await, 0);
    Ok(())
}

/// A lease whose Pod was not ready when the worker restarted is adopted by a later sweep once the Pod is ready, so
/// its verbs find the sandbox again instead of waiting for the lease to expire.
#[tokio::test]
async fn a_sweep_adopts_a_lease_whose_pod_became_ready_after_recovery() -> TestResult {
    let world = World::start().await?;
    let first = world.restarted(identified(), false).await?;
    let lease = lease_id("lease-late");
    first.lease(&lease_request()?, &lease).await?;
    let pod_ready = |ready: bool| {
        for ((kind, _), object) in world.cluster.state().objects.iter_mut() {
            if kind == "pods" {
                object["status"]["phase"] = json!(if ready { "Running" } else { "Pending" });
                object["status"]["containerStatuses"][0]["ready"] = json!(ready);
            }
        }
    };
    pod_ready(false);
    let second = world.restarted(identified(), false).await?;
    assert_eq!(second.recover_leases().await?.cold, 0);
    assert!(!second.holds_lease(&lease).await);

    pod_ready(true);
    assert_eq!(
        second.sweep_expired_leases().await?,
        0,
        "an adopted lease is not counted as expired"
    );
    assert!(second.holds_lease(&lease).await);
    Ok(())
}
