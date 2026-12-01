use std::sync::Arc;

use serde_json::json;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{
    CancelIntent, DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseEpoch, LeaseId, ProviderCleanupRequest,
    ProviderCleanupResponse, ProviderKind, ProviderLease, SandboxId, TenantId, WorkerId,
};
use trogon_sandbox_protocol::{AttemptLedger, AttemptLedgerError, AttemptPhase};
use wiremock::{MockServer, ResponseTemplate};

use super::tests::{TestResult, build_provider, mount, status};
use super::{ActiveLease, E2bDispatchError, E2bWorkerProvider, LeaseAccess, LeaseLifetime, PauseOwnership};
use crate::api::TrafficPrivacy;
use crate::envd::EnvdTarget;

fn identity(epoch: Option<LeaseEpoch>) -> Result<LeaseAttemptIdentity, Box<dyn std::error::Error>> {
    Ok(LeaseAttemptIdentity {
        lease_id: LeaseId::new("lease-1"),
        provider: ProviderKind::E2b,
        target: DispatchTarget {
            worker_id: WorkerId::new("worker-1")?,
            attempt_id: DispatchAttemptId::new("attempt-1")?,
            epoch,
        },
    })
}

fn receipt(identity: &LeaseAttemptIdentity) -> Result<ProviderLease, Box<dyn std::error::Error>> {
    Ok(ProviderLease {
        sandbox_id: SandboxId::new("sbx1")?,
        evidence_subject: "evidence".to_owned(),
        worker_id: Some(identity.target.worker_id.clone()),
        attempt_id: Some(identity.target.attempt_id.clone()),
        epoch: identity.target.epoch,
    })
}

#[test]
fn a_receipt_naming_the_assignment_is_accepted() -> TestResult {
    let identity = identity(Some(LeaseEpoch::new(2)?))?;
    assert!(E2bWorkerProvider::verify_receipt_identity(&identity, &receipt(&identity)?).is_ok());
    Ok(())
}

#[test]
fn a_receipt_naming_another_worker_attempt_or_epoch_is_refused() -> TestResult {
    let identity = identity(Some(LeaseEpoch::new(2)?))?;
    let mut other_worker = receipt(&identity)?;
    other_worker.worker_id = Some(WorkerId::new("worker-2")?);
    let mut other_attempt = receipt(&identity)?;
    other_attempt.attempt_id = Some(DispatchAttemptId::new("attempt-2")?);
    let mut other_epoch = receipt(&identity)?;
    other_epoch.epoch = Some(LeaseEpoch::new(3)?);
    for changed in [other_worker, other_attempt, other_epoch] {
        assert!(matches!(
            E2bWorkerProvider::verify_receipt_identity(&identity, &changed),
            Err(E2bDispatchError::ReceiptChangedAssignment)
        ));
    }
    Ok(())
}

#[test]
fn adoption_requires_the_retained_identity_and_sandbox() -> TestResult {
    let identity = identity(None)?;
    let receipt = receipt(&identity)?;
    assert!(E2bWorkerProvider::verify_adoption(&identity, &receipt, (&identity, Some("sbx1"))).is_ok());
    let mut other = identity.clone();
    other.lease_id = LeaseId::new("lease-2");
    for (retained, sandbox) in [(&other, Some("sbx1")), (&identity, Some("sbx2")), (&identity, None)] {
        assert!(matches!(
            E2bWorkerProvider::verify_adoption(&identity, &receipt, (retained, sandbox)),
            Err(E2bDispatchError::AdoptionMismatch)
        ));
    }
    Ok(())
}

fn active(provider: &E2bWorkerProvider, lease: &LeaseId) -> Result<ActiveLease, Box<dyn std::error::Error>> {
    Ok(ActiveLease {
        access: LeaseAccess::Ready,
        assignment: None,
        tenant: TenantId::new("t")?,
        gate: provider.lease_gate(lease),
        pause: PauseOwnership::Unowned,
        sandbox_id: "sbx1".to_owned(),
        target: EnvdTarget::for_sandbox(provider.api.config(), "sbx1", None, None)?,
        traffic_token: None,
        traffic_privacy: TrafficPrivacy::default(),
        domain: "e2b.test".to_owned(),
        exposed_ports: Vec::new(),
        lifetime: LeaseLifetime::Requested(60),
        region: None,
    })
}

#[tokio::test]
async fn recovery_never_replaces_a_lease_already_held() -> TestResult {
    let server = MockServer::start().await;
    let provider = build_provider(&server, false)?;
    let lease = LeaseId::new("lease-1");
    provider.install_recovered(&lease, active(&provider, &lease)?).await?;
    assert!(provider.active.lock().await.contains_key("lease-1"));
    assert!(matches!(
        provider.install_recovered(&lease, active(&provider, &lease)?).await,
        Err(E2bDispatchError::RecoveryWouldReplace)
    ));
    Ok(())
}

#[tokio::test]
async fn an_attempt_that_never_allocated_is_left_for_cleanup_on_restart() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let server = MockServer::start().await;
    let provider = build_provider(&server, false)?;
    let directory = tempfile::tempdir()?;
    let identity = identity(None)?;
    let path = directory.path().join("ledger.sqlite");
    let ledger = Arc::new(AttemptLedger::open(
        path.clone(),
        ProviderKind::E2b,
        Some(identity.target.worker_id.clone()),
    )?);
    let request = ProviderCleanupRequest {
        identity,
        intent: CancelIntent::Release,
    };
    ledger
        .cleanup(&request, None, |_| async { Ok::<(), std::io::Error>(()) })
        .await;
    // A crash between recording the cleanup request and settling it leaves the attempt requested.
    rusqlite::Connection::open(&path)?.execute("UPDATE attempts SET phase=2, backend_cleaned=0", [])?;
    assert_eq!(ledger.try_states().await?.len(), 1);
    provider.configure_dispatch_ledger(ledger)?;
    provider.initialize_dispatch(nats.jetstream().await).await?;
    assert!(provider.active.lock().await.is_empty());
    Ok(())
}

/// A ledger with `identity` ready on the sandbox `sbx1`.
async fn ready_ledger(
    directory: &std::path::Path,
    identity: &LeaseAttemptIdentity,
) -> Result<Arc<AttemptLedger>, Box<dyn std::error::Error>> {
    let ledger = Arc::new(AttemptLedger::open(
        directory.join("ledger.sqlite"),
        ProviderKind::E2b,
        Some(identity.target.worker_id.clone()),
    )?);
    let receipt = receipt(identity)?;
    ledger
        .dispatch(identity, &TenantId::new("t")?, || async {
            Ok::<_, AttemptLedgerError>(receipt)
        })
        .await?;
    Ok(ledger)
}

/// A ledger whose started attempt a restart queued for cleanup, holding `receipt`.
async fn queued_ledger(
    directory: &std::path::Path,
    identity: &LeaseAttemptIdentity,
    receipt: &ProviderLease,
) -> Result<Arc<AttemptLedger>, Box<dyn std::error::Error>> {
    let ledger = ready_ledger(directory, identity).await?;
    rusqlite::Connection::open(directory.join("ledger.sqlite"))?.execute(
        "UPDATE attempts SET phase=2, receipt=?1",
        [serde_json::to_vec(receipt)?],
    )?;
    Ok(ledger)
}

#[tokio::test]
async fn a_queued_attempt_recovery_cannot_vouch_for_is_left_for_cleanup() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let identity = identity(Some(LeaseEpoch::new(1)?))?;
    let mut changed = receipt(&identity)?;
    changed.attempt_id = Some(DispatchAttemptId::new("attempt-2")?);
    // Neither has a retained assignment, and the second one's receipt names another attempt.
    for retained in [receipt(&identity)?, changed] {
        let server = MockServer::start().await;
        let provider = build_provider(&server, false)?;
        let directory = tempfile::tempdir()?;
        let ledger = queued_ledger(directory.path(), &identity, &retained).await?;
        provider.configure_dispatch_ledger(ledger.clone())?;

        provider.initialize_dispatch(nats.jetstream().await).await?;

        assert!(provider.active.lock().await.is_empty());
        let lost = ledger.lost_leases().await?;
        assert_eq!(lost.len(), 1);
        assert_eq!(lost[0].identity, identity);
        assert_eq!(lost[0].phase, AttemptPhase::CleanupRequested);
    }
    Ok(())
}

#[tokio::test]
async fn a_cleanup_whose_receipt_names_another_attempt_deletes_nothing() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let server = MockServer::start().await;
    let provider = build_provider(&server, false)?;
    let directory = tempfile::tempdir()?;
    let identity = identity(Some(LeaseEpoch::new(1)?))?;
    let mut changed = receipt(&identity)?;
    changed.attempt_id = Some(DispatchAttemptId::new("attempt-2")?);
    let ledger = queued_ledger(directory.path(), &identity, &changed).await?;
    provider.configure_dispatch_ledger(ledger.clone())?;
    provider.initialize_dispatch(nats.jetstream().await).await?;
    let request = ProviderCleanupRequest {
        identity,
        intent: CancelIntent::Release,
    };

    let response = provider.cleanup_targeted(&request, &TenantId::new("t")?).await;

    assert!(
        matches!(response, ProviderCleanupResponse::Failed { .. }),
        "{response:?}"
    );
    assert_eq!(ledger.lost_leases().await?.len(), 1);
    assert!(server.received_requests().await.is_some_and(|calls| calls.is_empty()));
    Ok(())
}

fn native(sandbox: &str, state: &str) -> ResponseTemplate {
    status(
        200,
        json!({"sandboxID": sandbox, "state": state, "endAt": "2030-01-01T00:00:00Z"}),
    )
}

#[tokio::test]
async fn only_a_ready_allocation_still_standing_is_adopted() -> TestResult {
    let directory = tempfile::tempdir()?;
    let identity = identity(Some(LeaseEpoch::new(1)?))?;
    let ledger = ready_ledger(directory.path(), &identity).await?;
    let ready = ledger.try_states().await?.pop().ok_or("no attempt")?;
    assert!(E2bWorkerProvider::adoptable(&ready));
    let mut requested = ready.clone();
    requested.phase = AttemptPhase::CleanupRequested;
    let mut torn_down = ready.clone();
    torn_down.backend_cleaned = true;
    let mut never_started = ready;
    never_started.allocation_started = false;
    for skipped in [requested, torn_down, never_started] {
        assert!(!E2bWorkerProvider::adoptable(&skipped), "{skipped:?}");
    }
    Ok(())
}

#[tokio::test]
async fn the_native_check_tells_a_gone_a_replaced_and_a_paused_sandbox_apart() -> TestResult {
    let server = MockServer::start().await;
    let provider = build_provider(&server, false)?;
    let route = "/sandboxes/sbx1";
    {
        let _running = mount(&server, "GET", route, native("sbx1", "running")).await;
        assert!(provider.confirm_native("sbx1").await.is_ok());
    }
    {
        let _gone = mount(&server, "GET", route, status(404, json!({"message": "not found"}))).await;
        let gone = provider.confirm_native("sbx1").await;
        assert!(matches!(gone, Err(E2bDispatchError::NativeSandboxGone)), "{gone:?}");
    }
    {
        let _replaced = mount(&server, "GET", route, native("sbx2", "running")).await;
        let replaced = provider.confirm_native("sbx1").await;
        assert!(
            matches!(replaced, Err(E2bDispatchError::NativeIdentityUnconfirmed)),
            "{replaced:?}"
        );
    }
    {
        let _paused = mount(&server, "GET", route, native("sbx1", "paused")).await;
        let paused = provider.confirm_native("sbx1").await;
        assert!(
            matches!(paused, Err(E2bDispatchError::NativeSandboxPaused)),
            "{paused:?}"
        );
    }
    let _broken = mount(&server, "GET", route, status(500, json!({"message": "down"}))).await;
    let broken = provider.confirm_native("sbx1").await;
    assert!(matches!(broken, Err(E2bDispatchError::Api(_))), "{broken:?}");
    Ok(())
}

#[tokio::test]
async fn a_gone_or_replaced_sandbox_is_recorded_lost_without_aborting_recovery() -> TestResult {
    let identity = identity(Some(LeaseEpoch::new(1)?))?;
    for (failure, torn_down) in [
        (E2bDispatchError::NativeSandboxGone, true),
        (E2bDispatchError::NativeIdentityUnconfirmed, false),
    ] {
        let directory = tempfile::tempdir()?;
        let ledger = ready_ledger(directory.path(), &identity).await?;
        E2bWorkerProvider::record_unadopted(&ledger, &identity.lease_id, Err(failure)).await?;
        let lost = ledger.lost_leases().await?;
        assert_eq!(lost.len(), 1);
        assert_eq!(lost[0].identity, identity);
        assert_eq!(lost[0].backend_cleaned, torn_down);
    }
    Ok(())
}

#[tokio::test]
async fn a_paused_sandbox_stays_ready_and_any_other_failure_aborts_recovery() -> TestResult {
    let directory = tempfile::tempdir()?;
    let identity = identity(Some(LeaseEpoch::new(1)?))?;
    let ledger = ready_ledger(directory.path(), &identity).await?;
    E2bWorkerProvider::record_unadopted(&ledger, &identity.lease_id, Err(E2bDispatchError::NativeSandboxPaused))
        .await?;
    let aborted =
        E2bWorkerProvider::record_unadopted(&ledger, &identity.lease_id, Err(E2bDispatchError::AdoptionMismatch)).await;
    assert!(
        matches!(aborted, Err(E2bDispatchError::AdoptionMismatch)),
        "{aborted:?}"
    );
    assert!(ledger.lost_leases().await?.is_empty());
    let states = ledger.try_states().await?;
    assert!(states.iter().all(|state| state.phase == AttemptPhase::Ready));
    Ok(())
}
