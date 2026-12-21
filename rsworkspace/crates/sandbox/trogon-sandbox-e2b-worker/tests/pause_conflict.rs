#![cfg(target_os = "linux")]

mod authority_support;
mod ensure_support;
mod native_access_support;
mod native_command_support;
mod native_process_support;
mod native_recovery_response_support;
mod restart_support;
mod worker_process_support;

use std::sync::atomic::Ordering;
use std::time::Duration;

use ensure_support::Boxed;
use native_recovery_response_support::{Facade, Fault};
use restart_support::{Fixture, Lease};
use trogon_sandbox_contract::{
    ExactSandboxFreezeRequest, LeaseError, ProviderCleanupResponse, ProviderKind, SandboxFreezeRequest,
    SandboxFreezeResponse, SandboxId, SandboxPauseObservation,
};
use trogon_sandbox_e2b_worker::{ApiError, E2bApi, E2bConfig};
use trogon_sandbox_protocol::subjects;

async fn pause(fixture: &Fixture, lease: &Lease) -> Result<SandboxFreezeResponse, Boxed> {
    lease
        .request(
            fixture,
            subjects::provider_pause(ProviderKind::E2b, &lease.id),
            &SandboxFreezeRequest {
                lease_id: lease.id.clone(),
            },
        )
        .await
}

#[derive(Clone, Copy)]
enum ConflictInspection {
    Paused,
    Running,
    Unavailable,
}

async fn observe_pause_conflict(inspection: ConflictInspection) -> Result<(), Boxed> {
    let fixture = Fixture::start("pause-conflict", 66).await?;
    let control = &fixture.api.control;
    let facade = Facade::start(&fixture.api.url).await?;
    let (mut worker, heartbeat) = fixture.boot(&facade.url, &fixture.native.url).await?;
    let lease = Lease::new(&heartbeat, "pause-conflict", &[])?;
    let grant = lease.grant(&fixture).await?;
    if matches!(inspection, ConflictInspection::Paused) {
        control.allow_lifecycle.store(true, Ordering::SeqCst);
        assert_eq!(pause(&fixture, &lease).await?, SandboxFreezeResponse::Done);
    }
    control.allow_lifecycle.store(false, Ordering::SeqCst);
    if matches!(inspection, ConflictInspection::Unavailable) {
        facade.set_fault(Some(Fault::Unavailable));
    }
    let observer = E2bApi::new(
        E2bConfig::new(facade.url.clone(), "e2b.test", "fixture-key")?,
        Duration::from_secs(5),
    )?;
    let id = grant.sandbox_id.as_str();
    assert!(matches!(observer.pause_sandbox(id).await, Err(ApiError::Conflict(_))));
    let before = control.pauses.load(Ordering::SeqCst);
    let inspections = facade.counts().exact_gets;
    let response = pause(&fixture, &lease).await?;
    assert_eq!(control.pauses.load(Ordering::SeqCst), before + 1);
    assert_eq!(facade.counts().exact_gets, inspections + 1);
    let observed = observer.get_sandbox(id).await;
    match inspection {
        ConflictInspection::Paused => {
            assert_eq!(observed?.state, "paused");
            assert_eq!(response, SandboxFreezeResponse::Done);
        }
        ConflictInspection::Running => {
            assert_eq!(observed?.state, "running");
            assert!(matches!(
                response,
                SandboxFreezeResponse::Denied(LeaseError::Backend { .. })
            ));
        }
        ConflictInspection::Unavailable => {
            assert!(matches!(observed, Err(ApiError::Unavailable { status: 503, .. })));
            assert!(matches!(
                response,
                SandboxFreezeResponse::Denied(LeaseError::Backend { .. })
            ));
        }
    }
    let request = ExactSandboxFreezeRequest {
        lease_id: lease.id.clone(),
        sandbox_id: grant.sandbox_id.clone(),
    };
    let subject = subjects::provider_inspect_pause(ProviderKind::E2b, &lease.id);
    let observation: SandboxPauseObservation = lease.request(&fixture, subject.clone(), &request).await?;
    assert_eq!(
        observation,
        match inspection {
            ConflictInspection::Paused => SandboxPauseObservation::FullSnapshot,
            ConflictInspection::Running => SandboxPauseObservation::Running,
            ConflictInspection::Unavailable => SandboxPauseObservation::Unconfirmed,
        }
    );
    let inspections = facade.counts().exact_gets;
    let mismatched = ExactSandboxFreezeRequest {
        sandbox_id: SandboxId::new("another-sandbox")?,
        ..request
    };
    let observation: SandboxPauseObservation = lease.request(&fixture, subject, &mismatched).await?;
    assert_eq!(observation, SandboxPauseObservation::Unconfirmed);
    assert_eq!(facade.counts().exact_gets, inspections);
    assert_eq!(control.pauses.load(Ordering::SeqCst), before + 1);
    assert_eq!(control.connects.load(Ordering::SeqCst), 0);

    // Recovery may restore a completed manual pause. A running sandbox needs
    // no connect, and an unavailable inspection cannot authorize one.
    let settle_subject = subjects::provider_settle_pause(ProviderKind::E2b, &lease.id);
    let exact = ExactSandboxFreezeRequest {
        lease_id: lease.id.clone(),
        sandbox_id: grant.sandbox_id.clone(),
    };
    if !matches!(inspection, ConflictInspection::Paused) {
        let settled: SandboxFreezeResponse = lease.request(&fixture, settle_subject, &exact).await?;
        assert_eq!(
            matches!(settled, SandboxFreezeResponse::Done),
            matches!(inspection, ConflictInspection::Running)
        );
        assert_eq!(control.connects.load(Ordering::SeqCst), 0);
        facade.set_fault(None);
        control.allow_lifecycle.store(true, Ordering::SeqCst);
        let inspections = facade.counts().exact_gets;
        assert_eq!(pause(&fixture, &lease).await?, SandboxFreezeResponse::Done);
        assert_eq!(
            facade.counts().exact_gets,
            inspections,
            "an ordinary success needs no inspection"
        );
        assert_eq!(observer.get_sandbox(id).await?.state, "paused");
    }
    worker.stop()?;
    facade.shutdown().await;
    fixture.finish().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_conflict_on_paused_sandbox_reports_done() -> Result<(), Boxed> {
    observe_pause_conflict(ConflictInspection::Paused).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_conflict_on_running_sandbox_is_denied_and_can_retry() -> Result<(), Boxed> {
    observe_pause_conflict(ConflictInspection::Running).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_conflict_with_unavailable_inspection_is_denied_and_can_retry() -> Result<(), Boxed> {
    observe_pause_conflict(ConflictInspection::Unavailable).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delayed_native_pause_fences_replacement_resume_and_allows_exact_cleanup() -> Result<(), Boxed> {
    let fixture = Fixture::start("delayed-pause", 65).await?;
    let control = &fixture.api.control;
    control.allow_lifecycle.store(true, Ordering::SeqCst);
    let (mut worker, heartbeat) = fixture.boot(&fixture.api.url, &fixture.native.url).await?;
    let lease = Lease::new(&heartbeat, "delayed-pause", &[])?;
    let grant = lease.grant(&fixture).await?;
    let observer = E2bApi::new(
        E2bConfig::new(fixture.api.url.clone(), "e2b.test", "fixture-key")?,
        Duration::from_secs(5),
    )?;
    let held = {
        let accepted = control.hold_next_pause();
        let original = pause(&fixture, &lease);
        tokio::pin!(original);
        let held = tokio::select! {
            reached = tokio::time::timeout(Duration::from_secs(5), accepted) => reached??,
            reply = &mut original => panic!("original worker replied before its pause landed: {reply:?}"),
        };
        worker.kill()?;
        held
    };
    let (mut replacement, recovered) = fixture.boot(&fixture.api.url, &fixture.native.url).await?;
    assert_eq!(recovered.capacity.current_leases, 1);
    assert_eq!(observer.get_sandbox(grant.sandbox_id.as_str()).await?.state, "running");
    let request = SandboxFreezeRequest {
        lease_id: lease.id.clone(),
    };
    for subject in [
        subjects::provider_pause(ProviderKind::E2b, &lease.id),
        subjects::provider_resume(ProviderKind::E2b, &lease.id),
    ] {
        let response: SandboxFreezeResponse = lease.request(&fixture, subject, &request).await?;
        assert!(matches!(
            response,
            SandboxFreezeResponse::Denied(LeaseError::Backend { .. })
        ));
    }
    held.release
        .send(())
        .map_err(|()| "provider no longer holds the pause request")?;
    tokio::time::timeout(Duration::from_secs(5), held.applied).await??;
    assert_eq!(observer.get_sandbox(grant.sandbox_id.as_str()).await?.state, "paused");
    assert_eq!(control.pauses.load(Ordering::SeqCst), 1);
    assert_eq!(control.connects.load(Ordering::SeqCst), 0);
    // A second restart sees a paused native sandbox and retains the same cleanup authority.
    replacement.kill()?;
    let (mut final_worker, _) = fixture.boot(&fixture.api.url, &fixture.native.url).await?;
    assert!(matches!(
        lease.release(&fixture).await?,
        ProviderCleanupResponse::Cleaned { .. }
    ));
    assert_eq!(control.deletes.load(Ordering::SeqCst), 1);
    assert!(matches!(
        observer.get_sandbox(grant.sandbox_id.as_str()).await,
        Err(ApiError::NotFound(_))
    ));
    final_worker.stop()?;
    fixture.finish().await
}
