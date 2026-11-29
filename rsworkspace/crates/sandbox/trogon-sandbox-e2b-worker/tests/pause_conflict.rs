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
use trogon_sandbox_contract::{LeaseError, ProviderKind, SandboxFreezeRequest, SandboxFreezeResponse};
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
    let was_paused = control.paused.load(Ordering::SeqCst);
    let inspections = facade.counts().exact_gets;
    let response = pause(&fixture, &lease).await?;
    assert_eq!(control.pauses.load(Ordering::SeqCst), before + 1);
    assert_eq!(control.paused.load(Ordering::SeqCst), was_paused);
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
    if !matches!(inspection, ConflictInspection::Paused) {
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
