//! A targeted cleanup of a receipted attempt answers from its first stop confirmation.

use trogon_sandbox_contract::{
    CancelIntent, DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseEpoch, ProviderCleanupRequest,
    ProviderCleanupResponse, ProviderKind, TenantId, WorkerId,
};
use trogon_sandbox_protocol::AttemptLedger;

use super::teardown_tests::stopped_but_present;
use super::*;

/// How a [`receipted_cleanup`] left its lease and answered, if it answered in time.
struct Cleanup {
    answer: Option<ProviderCleanupResponse>,
    held: bool,
}

/// Cleans up a receipted attempt. The Docker API answers one inspection of the killed container and then hangs.
async fn receipted_cleanup(lease_held: bool, running: bool) -> Result<Cleanup, Box<dyn Error>> {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::ApiError).await?;
    api.remote.stop_answers.store(1, Ordering::SeqCst);
    api.remote.running.store(running, Ordering::SeqCst);
    let directory = tempfile::tempdir()?;
    let worker_id = WorkerId::new("command-fixture")?;
    let ledger = Arc::new(AttemptLedger::open(
        directory.path().join("dispatch.sqlite"),
        ProviderKind::LocalDocker,
        Some(worker_id.clone()),
    )?);
    let (provider, lease_id) = stopped_but_present(&api, server.client().await).await?;
    let provider = Arc::new(provider.with_dispatch_ledger(Arc::clone(&ledger))?);
    let tenant = TenantId::new("acme")?;
    let target = DispatchTarget {
        worker_id,
        attempt_id: DispatchAttemptId::new("attempt-a")?,
        epoch: Some(LeaseEpoch::new(1)?),
    };
    let identity = LeaseAttemptIdentity {
        lease_id: lease_id.clone(),
        provider: ProviderKind::LocalDocker,
        target: target.clone(),
    };
    let receipt = ProviderLease {
        sandbox_id: SandboxId::new("command-fixture")?,
        evidence_subject: "unused".into(),
        worker_id: Some(target.worker_id.clone()),
        attempt_id: Some(target.attempt_id.clone()),
        epoch: target.epoch,
    };
    ledger
        .dispatch(&identity, &tenant, || async { Ok::<_, anyhow::Error>(receipt) })
        .await?;
    if lease_held {
        let mut active = provider.active.lock().await;
        let held = active
            .get_mut(lease_id.as_str())
            .ok_or("the fixture lease is not active")?;
        held.dispatch_target = Some(target);
        held.dispatch_target_bound = true;
    } else {
        // An earlier cleanup killed the container and released the lease.
        provider.active.lock().await.remove(lease_id.as_str());
        api.remote.cleanup_attempts.store(1, Ordering::SeqCst);
    }
    let request = ProviderCleanupRequest {
        identity,
        intent: CancelIntent::Release,
    };
    let answer = tokio::time::timeout(Duration::from_secs(5), provider.cleanup_targeted(&request, &tenant))
        .await
        .ok();
    let held = provider.active.lock().await.contains_key(lease_id.as_str());
    api.shutdown().await?;
    Ok(Cleanup { answer, held })
}

#[tokio::test]
async fn a_cleanup_that_released_its_lease_does_not_wait_on_another_inspection() -> TestResult {
    let cleanup = receipted_cleanup(true, false).await?;
    assert!(
        matches!(cleanup.answer, Some(ProviderCleanupResponse::Cleaned { .. })),
        "{:?}",
        cleanup.answer
    );
    assert!(!cleanup.held, "the cleanup kept the lease");
    Ok(())
}

#[tokio::test]
async fn a_cleanup_retried_after_the_release_inspects_its_container_once() -> TestResult {
    let cleanup = receipted_cleanup(false, false).await?;
    assert!(
        matches!(cleanup.answer, Some(ProviderCleanupResponse::Cleaned { .. })),
        "{:?}",
        cleanup.answer
    );
    Ok(())
}

#[tokio::test]
async fn a_cleanup_retried_while_its_container_runs_is_refused() -> TestResult {
    let cleanup = receipted_cleanup(false, true).await?;
    assert!(
        matches!(cleanup.answer, Some(ProviderCleanupResponse::Failed { .. })),
        "{:?}",
        cleanup.answer
    );
    Ok(())
}
