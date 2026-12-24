//! Attempts a worker lost: how the ledger records them, reports them and settles them.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use trogon_sandbox_contract::{
    CancelIntent, DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseEpoch, LeaseId, ProviderCleanupRequest,
    ProviderCleanupResponse, ProviderKind, ProviderLease, SandboxId, TenantId,
};
use trogon_sandbox_protocol::{Adoption, AttemptLedger, AttemptPhase, LostBackend};

type Boxed = Box<dyn std::error::Error + Send + Sync>;
type TestResult = Result<(), Boxed>;

fn open(path: &Path) -> Result<AttemptLedger, Boxed> {
    Ok(AttemptLedger::open(path, ProviderKind::Fly, None)?)
}

fn identity(ledger: &AttemptLedger, lease: &str) -> Result<LeaseAttemptIdentity, Boxed> {
    Ok(LeaseAttemptIdentity {
        lease_id: LeaseId::new(lease),
        provider: ProviderKind::Fly,
        target: DispatchTarget {
            worker_id: ledger.worker_id().clone(),
            attempt_id: DispatchAttemptId::new(format!("attempt-{lease}"))?,
            epoch: Some(LeaseEpoch::FIRST),
        },
    })
}

fn receipt(sandbox: &str) -> Result<ProviderLease, Boxed> {
    Ok(ProviderLease {
        epoch: None,
        sandbox_id: SandboxId::new(sandbox)?,
        evidence_subject: format!("sandbox.evidence.{sandbox}"),
        worker_id: None,
        attempt_id: None,
    })
}

async fn ready(ledger: &AttemptLedger, lease: &str) -> Result<LeaseAttemptIdentity, Boxed> {
    let identity = identity(ledger, lease)?;
    let sandbox = format!("backend-{lease}");
    ledger
        .dispatch(&identity, &TenantId::new("t")?, || async { receipt(&sandbox) })
        .await?;
    Ok(identity)
}

/// Runs a cleanup and reports whether its teardown ran.
async fn clean(ledger: &AttemptLedger, identity: &LeaseAttemptIdentity, intent: CancelIntent) -> (bool, bool) {
    let ran = AtomicBool::new(false);
    let request = ProviderCleanupRequest {
        identity: identity.clone(),
        intent,
    };
    let response = ledger
        .cleanup(&request, None, |_| async {
            ran.store(true, Ordering::SeqCst);
            Ok::<(), Boxed>(())
        })
        .await;
    (
        matches!(response, ProviderCleanupResponse::Cleaned { .. }),
        ran.load(Ordering::SeqCst),
    )
}

async fn state(ledger: &AttemptLedger, lease: &str) -> Result<Option<trogon_sandbox_protocol::CleanupState>, Boxed> {
    Ok(ledger
        .try_states()
        .await?
        .into_iter()
        .find(|state| state.identity.lease_id.as_str() == lease))
}

#[tokio::test]
async fn a_lease_lost_with_its_backend_gone_is_reported_and_released_without_a_teardown() -> TestResult {
    let dir = tempfile::tempdir()?;
    let ledger = open(&dir.path().join("ledger.sqlite3"))?;
    let lost = ready(&ledger, "gone").await?;

    assert_eq!(
        ledger.record_lease_lost(&lost.lease_id, LostBackend::Gone).await?,
        Some(lost.clone())
    );
    let reported = ledger.lost_leases().await?;
    assert_eq!(reported.len(), 1);
    assert_eq!(reported[0].identity, lost);
    assert_eq!(reported[0].phase, AttemptPhase::CleanupRequested);
    assert!(reported[0].backend_cleaned);
    assert!(reported[0].receipt.is_some(), "the receipt stays for the record");
    assert!(
        ledger.held_leases().await?.is_empty(),
        "a gone backend holds no capacity"
    );

    assert_eq!(
        clean(&ledger, &lost, CancelIntent::Release).await,
        (true, false),
        "the broker's release confirms without tearing down again"
    );
    assert!(ledger.lost_leases().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_lease_lost_with_an_unknown_backend_stays_held_and_is_torn_down() -> TestResult {
    let dir = tempfile::tempdir()?;
    let ledger = open(&dir.path().join("ledger.sqlite3"))?;
    let lost = ready(&ledger, "unsure").await?;

    assert_eq!(
        ledger.record_lease_lost(&lost.lease_id, LostBackend::Unknown).await?,
        Some(lost.clone())
    );
    let reported = ledger.lost_leases().await?;
    assert_eq!(reported.len(), 1);
    assert!(!reported[0].backend_cleaned);
    assert_eq!(ledger.held_leases().await?, [lost.lease_id.clone()].into());
    assert!(
        !ledger.settle_lost(&lost).await?,
        "a backend that may exist is left for its cleanup"
    );

    assert_eq!(clean(&ledger, &lost, CancelIntent::Release).await, (true, true));
    assert!(ledger.held_leases().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_purge_of_a_gone_backend_still_runs_its_teardown() -> TestResult {
    let dir = tempfile::tempdir()?;
    let ledger = open(&dir.path().join("ledger.sqlite3"))?;
    let lost = ready(&ledger, "gone").await?;
    ledger.record_lease_lost(&lost.lease_id, LostBackend::Gone).await?;

    assert_eq!(
        clean(&ledger, &lost, CancelIntent::Purge).await,
        (true, true),
        "a purge also destroys retained data"
    );
    Ok(())
}

#[tokio::test]
async fn a_cleaned_or_unknown_lease_is_not_recorded_lost() -> TestResult {
    let dir = tempfile::tempdir()?;
    let ledger = open(&dir.path().join("ledger.sqlite3"))?;
    let done = ready(&ledger, "done").await?;
    clean(&ledger, &done, CancelIntent::Release).await;

    assert_eq!(ledger.record_lease_lost(&done.lease_id, LostBackend::Gone).await?, None);
    assert_eq!(
        ledger
            .record_lease_lost(&LeaseId::new("never"), LostBackend::Gone)
            .await?,
        None
    );
    assert!(ledger.lost_leases().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn recording_an_assignment_loss_requires_its_exact_identity() -> TestResult {
    let dir = tempfile::tempdir()?;
    let ledger = open(&dir.path().join("ledger.sqlite3"))?;
    let current = ready(&ledger, "same-lease").await?;
    let mut stale = current.clone();
    stale.target.epoch = Some(LeaseEpoch::new(2)?);

    assert!(!ledger.record_attempt_lost(&stale, LostBackend::Gone).await?);
    stale.target = current.target.clone();
    stale.target.attempt_id = DispatchAttemptId::new("another-attempt")?;
    assert!(!ledger.record_attempt_lost(&stale, LostBackend::Gone).await?);
    assert!(ledger.lost_leases().await?.is_empty());

    assert!(ledger.record_attempt_lost(&current, LostBackend::Unknown).await?);
    assert!(!ledger.lost_leases().await?[0].backend_cleaned);
    assert!(ledger.record_attempt_lost(&current, LostBackend::Gone).await?);
    assert!(ledger.lost_leases().await?[0].backend_cleaned);
    assert_eq!(clean(&ledger, &current, CancelIntent::Release).await, (true, false));
    assert!(!ledger.record_attempt_lost(&current, LostBackend::Gone).await?);
    Ok(())
}

#[tokio::test]
async fn recovery_serializes_teardown_with_broker_release() -> TestResult {
    let dir = tempfile::tempdir()?;
    let ledger = open(&dir.path().join("ledger.sqlite3"))?;
    let lost = ready(&ledger, "recovering").await?;
    let resume = tokio::sync::Notify::new();
    let mut recovery = Box::pin(ledger.teardown_lost_attempt(&lost, |_| async {
        resume.notified().await;
        Ok::<(), Boxed>(())
    }));
    assert!(futures::poll!(recovery.as_mut()).is_pending());
    let mut release = Box::pin(clean(&ledger, &lost, CancelIntent::Release));
    assert!(futures::poll!(release.as_mut()).is_pending());
    assert!(!ledger.lost_leases().await?[0].backend_cleaned);

    resume.notify_one();
    recovery.await?;
    assert_eq!(release.await, (true, false));
    assert!(ledger.lost_leases().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn recording_a_loss_waits_for_the_dispatch_in_flight() -> TestResult {
    let dir = tempfile::tempdir()?;
    let ledger = Arc::new(open(&dir.path().join("ledger.sqlite3"))?);
    let lost = identity(&ledger, "racing")?;
    let entered = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    let dispatch = tokio::spawn({
        let (ledger, lost, entered, resume) = (ledger.clone(), lost.clone(), entered.clone(), resume.clone());
        async move {
            ledger
                .dispatch(&lost, &TenantId::new("t")?, || async {
                    entered.notify_one();
                    resume.notified().await;
                    receipt("backend-racing")
                })
                .await
        }
    });
    entered.notified().await;
    let record = tokio::spawn({
        let (ledger, lease) = (ledger.clone(), lost.lease_id.clone());
        async move { ledger.record_lease_lost(&lease, LostBackend::Gone).await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!record.is_finished(), "the loss waits for the allocation to settle");

    resume.notify_one();
    dispatch.await??;
    assert_eq!(record.await??, Some(lost));
    assert_eq!(
        state(&ledger, "racing").await?.map(|state| state.phase),
        Some(AttemptPhase::CleanupRequested),
        "the loss lands on the attempt the dispatch made ready"
    );
    Ok(())
}

#[tokio::test]
async fn unadopted_ready_attempts_are_queued_with_their_backend_unknown() -> TestResult {
    let dir = tempfile::tempdir()?;
    let ledger = open(&dir.path().join("ledger.sqlite3"))?;
    let adopted = ready(&ledger, "adopted").await?;
    let orphan = ready(&ledger, "orphan").await?;
    let queued = ready(&ledger, "queued").await?;
    ledger.record_lease_lost(&queued.lease_id, LostBackend::Gone).await?;

    let marked = ledger
        .record_unadopted_lost(&BTreeSet::from([adopted.lease_id.clone()]))
        .await?;

    assert_eq!(marked, vec![orphan.clone()], "only ready attempts are queued");
    assert_eq!(
        state(&ledger, "adopted").await?.map(|state| state.phase),
        Some(AttemptPhase::Ready)
    );
    let orphan_state = state(&ledger, "orphan").await?.ok_or("orphan row")?;
    assert_eq!(orphan_state.phase, AttemptPhase::CleanupRequested);
    assert!(!orphan_state.backend_cleaned);
    assert!(
        state(&ledger, "queued")
            .await?
            .is_some_and(|state| state.backend_cleaned),
        "an attempt already queued keeps what it recorded"
    );
    Ok(())
}

#[tokio::test]
async fn settling_a_gone_attempt_cleans_it_only_for_its_exact_identity() -> TestResult {
    let dir = tempfile::tempdir()?;
    let ledger = open(&dir.path().join("ledger.sqlite3"))?;
    let lost = ready(&ledger, "gone").await?;
    ledger.record_lease_lost(&lost.lease_id, LostBackend::Gone).await?;
    let mut other_epoch = lost.clone();
    other_epoch.target.epoch = Some(LeaseEpoch::new(2)?);

    assert!(!ledger.settle_lost(&other_epoch).await?);
    assert!(ledger.settle_lost(&lost).await?);
    assert!(ledger.lost_leases().await?.is_empty());
    assert!(state(&ledger, "gone").await?.is_none(), "the attempt is cleaned");
    assert!(!ledger.settle_lost(&lost).await?, "settling twice changes nothing");
    assert_eq!(
        clean(&ledger, &lost, CancelIntent::Release).await,
        (true, false),
        "a late release of a settled attempt confirms"
    );
    Ok(())
}

#[tokio::test]
async fn an_attempt_a_purge_escalated_is_not_settled() -> TestResult {
    let dir = tempfile::tempdir()?;
    let ledger = open(&dir.path().join("ledger.sqlite3"))?;
    let lost = ready(&ledger, "gone").await?;
    ledger.record_lease_lost(&lost.lease_id, LostBackend::Gone).await?;
    let request = ProviderCleanupRequest {
        identity: lost.clone(),
        intent: CancelIntent::Purge,
    };
    let failed = ledger
        .cleanup(&request, None, |_| async {
            Err::<(), Boxed>("snapshot store down".into())
        })
        .await;
    assert!(matches!(failed, ProviderCleanupResponse::Failed { .. }));

    assert!(!ledger.settle_lost(&lost).await?, "the purge still owes its teardown");
    Ok(())
}

#[tokio::test]
async fn a_recorded_loss_survives_a_restart() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("ledger.sqlite3");
    let ledger = open(&path)?;
    let lost = ready(&ledger, "gone").await?;
    let restarted = ready(&ledger, "restarted").await?;
    ledger.record_lease_lost(&lost.lease_id, LostBackend::Gone).await?;
    drop(ledger);

    let ledger = open(&path)?;
    let mut reported: Vec<_> = ledger
        .lost_leases()
        .await?
        .into_iter()
        .map(|state| (state.identity, state.backend_cleaned))
        .collect();
    reported.sort_by(|a, b| a.0.lease_id.as_str().cmp(b.0.lease_id.as_str()));
    assert_eq!(
        reported,
        vec![(lost, true), (restarted, false)],
        "a restart queues every unfinished attempt, and they are reported too"
    );
    Ok(())
}

#[tokio::test]
async fn adopting_ready_attempts_serves_the_found_and_reports_the_rest() -> TestResult {
    let dir = tempfile::tempdir()?;
    let ledger = open(&dir.path().join("ledger.sqlite3"))?;
    let kept = ready(&ledger, "kept").await?;
    let gone = ready(&ledger, "gone").await?;
    let unknown = ready(&ledger, "unknown").await?;
    let seen = std::sync::Mutex::new(Vec::new());

    let adopted = ledger
        .adopt_ready(|state, receipt| {
            seen.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(receipt.sandbox_id.as_str().to_owned());
            let found = match state.identity.lease_id.as_str() {
                "kept" => Adoption::Adopted,
                "gone" => Adoption::Lost(LostBackend::Gone),
                _ => Adoption::Lost(LostBackend::Unknown),
            };
            async move { Ok::<_, Boxed>(found) }
        })
        .await?;

    assert_eq!(adopted, BTreeSet::from([kept.lease_id.clone()]));
    let mut seen = seen.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    seen.sort();
    assert_eq!(
        seen,
        ["backend-gone", "backend-kept", "backend-unknown"],
        "each receipt is looked up"
    );
    assert_eq!(
        state(&ledger, "kept").await?.map(|state| state.phase),
        Some(AttemptPhase::Ready)
    );
    let gone_state = state(&ledger, "gone").await?.ok_or("gone row")?;
    assert_eq!(gone_state.phase, AttemptPhase::CleanupRequested);
    assert!(
        gone_state.backend_cleaned,
        "a backend the lookup found gone needs no teardown"
    );
    let unknown_state = state(&ledger, "unknown").await?.ok_or("unknown row")?;
    assert_eq!(unknown_state.phase, AttemptPhase::CleanupRequested);
    assert!(
        !unknown_state.backend_cleaned,
        "a backend nobody vouches for is still torn down"
    );
    let mut lost: Vec<_> = ledger
        .lost_leases()
        .await?
        .into_iter()
        .map(|state| state.identity)
        .collect();
    lost.sort_by(|a, b| a.lease_id.as_str().cmp(b.lease_id.as_str()));
    assert_eq!(lost, vec![gone, unknown]);
    Ok(())
}

#[tokio::test]
async fn a_failed_lookup_stops_the_adoption_and_leaves_the_attempts_ready() -> TestResult {
    let dir = tempfile::tempdir()?;
    let ledger = open(&dir.path().join("ledger.sqlite3"))?;
    ready(&ledger, "first").await?;
    ready(&ledger, "second").await?;

    let failed = ledger
        .adopt_ready(|_, _| async { Err::<Adoption, Boxed>("the backend is unreachable".into()) })
        .await;

    assert!(failed.is_err());
    for lease in ["first", "second"] {
        assert_eq!(
            state(&ledger, lease).await?.map(|state| state.phase),
            Some(AttemptPhase::Ready),
            "{lease}"
        );
    }
    assert!(ledger.lost_leases().await?.is_empty());
    Ok(())
}
