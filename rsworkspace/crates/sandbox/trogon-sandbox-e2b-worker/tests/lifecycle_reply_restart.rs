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
use restart_support::{Fixture, Lease, refuses, snapshot};
use trogon_sandbox_contract::{FreezeAction, LeaseError, ProviderKind, SandboxFreezeRequest, SandboxFreezeResponse};
use trogon_sandbox_e2b_worker::{ApiError, E2bApi, E2bConfig};
use trogon_sandbox_protocol::subjects;

async fn request(fixture: &Fixture, lease: &Lease, action: FreezeAction) -> Result<SandboxFreezeResponse, Boxed> {
    let subject = match action {
        FreezeAction::Pause => subjects::provider_pause(ProviderKind::E2b, &lease.id),
        FreezeAction::Resume => subjects::provider_resume(ProviderKind::E2b, &lease.id),
    };
    lease
        .request(
            fixture,
            subject,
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
        assert_eq!(
            request(&fixture, &lease, FreezeAction::Pause).await?,
            SandboxFreezeResponse::Done
        );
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
    let changes = control.state_changes.load(Ordering::SeqCst);
    let inspections = facade.counts().exact_gets;
    let response = request(&fixture, &lease, FreezeAction::Pause).await?;
    assert_eq!(control.pauses.load(Ordering::SeqCst), before + 1);
    assert_eq!(control.state_changes.load(Ordering::SeqCst), changes);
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
        assert_eq!(
            request(&fixture, &lease, FreezeAction::Pause).await?,
            SandboxFreezeResponse::Done
        );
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

/// Kill the worker only after the provider has changed state and while it still holds the HTTP reply.
async fn crash_after_effect(action: FreezeAction) -> Result<(Fixture, Lease), Boxed> {
    let fixture = Fixture::start("lifecycle-reply", 64).await?;
    let control = &fixture.api.control;
    control.allow_lifecycle.store(true, Ordering::SeqCst);
    let (mut worker, heartbeat) = fixture.boot(&fixture.api.url, &fixture.native.url).await?;
    let mut lease = Lease::new(&heartbeat, "lifecycle-reply", &[])?;
    // A fresh resume carries the requested TTL. Keep it within the native fixture's 90-second lifetime.
    lease.dispatch.request.ttl_seconds = 60;
    lease.grant(&fixture).await?;
    if action.resumes() {
        assert_eq!(
            request(&fixture, &lease, FreezeAction::Pause).await?,
            SandboxFreezeResponse::Done
        );
    }
    assert_eq!(control.paused.load(Ordering::SeqCst), action.resumes());
    let before = control.state_changes.load(Ordering::SeqCst);
    {
        let (applied, release) = control.hold_next_reply();
        let original = request(&fixture, &lease, action);
        tokio::pin!(original);
        tokio::select! {
            reached = tokio::time::timeout(Duration::from_secs(5), applied) => reached??,
            reply = &mut original => panic!("worker answered before receiving the provider reply: {reply:?}"),
        }
        assert_eq!(control.paused.load(Ordering::SeqCst), !action.resumes());
        assert_eq!(control.state_changes.load(Ordering::SeqCst), before + 1);
        assert!(worker.is_alive()?);
        worker.kill()?;
        drop(release);
    }
    Ok((fixture, lease))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn applied_pause_survives_crash_and_replacement_refuses_readiness() -> Result<(), Boxed> {
    let (fixture, lease) = crash_after_effect(FreezeAction::Pause).await?;
    let control = &fixture.api.control;
    let assignments = snapshot(&fixture.context, "sandbox-e2b-assignments").await?;
    assert!(assignments.values.contains_key(&lease.assignment_key()?));
    let inspections = control.gets.load(Ordering::SeqCst);
    let (mut replacement, mut heartbeats) = fixture.spawn(&fixture.api.url, &fixture.native.url).await?;
    refuses(&mut replacement, &mut heartbeats).await?;
    assert!(
        control.gets.load(Ordering::SeqCst) > inspections,
        "replacement must inspect the owned sandbox"
    );
    assert!(control.paused.load(Ordering::SeqCst));
    assert_eq!(control.pauses.load(Ordering::SeqCst), 1);
    assert_eq!(control.connects.load(Ordering::SeqCst), 0);
    assert_eq!(control.state_changes.load(Ordering::SeqCst), 1);
    assert_eq!(control.creates.load(Ordering::SeqCst), 1);
    assert_eq!(control.deletes.load(Ordering::SeqCst), 0);
    assert!(snapshot(&fixture.context, "sandbox-e2b-assignments").await? == assignments);
    fixture.finish().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn applied_resume_survives_crash_and_original_lease_can_retry() -> Result<(), Boxed> {
    let (fixture, lease) = crash_after_effect(FreezeAction::Resume).await?;
    let control = &fixture.api.control;
    let inspections = control.gets.load(Ordering::SeqCst);
    let (mut replacement, heartbeat) = fixture.boot(&fixture.api.url, &fixture.native.url).await?;
    assert_eq!(heartbeat.worker_id, lease.target.worker_id);
    assert_eq!(heartbeat.capacity.current_leases, 1);
    assert!(control.gets.load(Ordering::SeqCst) > inspections);
    assert!(!control.paused.load(Ordering::SeqCst));
    assert_eq!(control.pauses.load(Ordering::SeqCst), 1);
    assert_eq!(control.connects.load(Ordering::SeqCst), 1);
    assert_eq!(
        request(&fixture, &lease, FreezeAction::Resume).await?,
        SandboxFreezeResponse::Done
    );
    assert_eq!(control.connects.load(Ordering::SeqCst), 2);
    assert_eq!(
        control.state_changes.load(Ordering::SeqCst),
        2,
        "retry must preserve the running state"
    );
    assert_eq!(
        request(&fixture, &lease, FreezeAction::Pause).await?,
        SandboxFreezeResponse::Done
    );
    assert!(control.paused.load(Ordering::SeqCst));
    assert_eq!(control.pauses.load(Ordering::SeqCst), 2);
    assert_eq!(control.state_changes.load(Ordering::SeqCst), 3);
    assert_eq!(control.creates.load(Ordering::SeqCst), 1);
    assert_eq!(control.deletes.load(Ordering::SeqCst), 0);
    replacement.stop()?;
    fixture.finish().await
}

/// Characterizes the ResumePreserved counterexample when an accepted native pause outlives its caller.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delayed_native_pause_undoes_acknowledged_resume_after_worker_restart() -> Result<(), Boxed> {
    let fixture = Fixture::start("delayed-pause", 65).await?;
    let control = &fixture.api.control;
    control.allow_lifecycle.store(true, Ordering::SeqCst);
    let (mut worker, heartbeat) = fixture.boot(&fixture.api.url, &fixture.native.url).await?;
    let lease = Lease::new(&heartbeat, "delayed-pause", &[])?;
    let grant = lease.grant(&fixture).await?;
    let sandbox_id = grant.sandbox_id.as_str();
    let observer = E2bApi::new(
        E2bConfig::new(fixture.api.url.clone(), "e2b.test", "fixture-key")?,
        Duration::from_secs(5),
    )?;

    let held = {
        let accepted = control.hold_next_pause_before_apply();
        let original = request(&fixture, &lease, FreezeAction::Pause);
        tokio::pin!(original);
        let held = tokio::select! {
            arrived = tokio::time::timeout(Duration::from_secs(5), accepted) => arrived??,
            reply = &mut original => panic!("worker answered before provider released the pause: {reply:?}"),
        };
        assert_eq!(control.pauses.load(Ordering::SeqCst), 1);
        assert_eq!(control.state_changes.load(Ordering::SeqCst), 0);
        assert!(worker.is_alive()?);
        worker.kill()?;
        held
    };
    let (mut replacement, recovered) = fixture.boot(&fixture.api.url, &fixture.native.url).await?;
    assert_eq!(recovered.worker_id, lease.target.worker_id);
    assert_eq!(recovered.capacity.current_leases, 1);
    assert_eq!(
        request(&fixture, &lease, FreezeAction::Pause).await?,
        SandboxFreezeResponse::Done
    );
    assert_eq!(observer.get_sandbox(sandbox_id).await?.state, "paused");
    assert_eq!(
        request(&fixture, &lease, FreezeAction::Resume).await?,
        SandboxFreezeResponse::Done
    );
    assert_eq!(observer.get_sandbox(sandbox_id).await?.state, "running");
    assert_eq!(control.state_changes.load(Ordering::SeqCst), 2);

    held.release
        .send(())
        .expect("the provider must still own the first pause");
    tokio::time::timeout(Duration::from_secs(5), held.applied).await??;
    assert_eq!(observer.get_sandbox(sandbox_id).await?.state, "paused");
    assert_eq!(control.state_changes.load(Ordering::SeqCst), 3);
    assert_eq!(control.pauses.load(Ordering::SeqCst), 2);
    assert_eq!(control.connects.load(Ordering::SeqCst), 1);
    assert_eq!(control.creates.load(Ordering::SeqCst), 1);
    assert_eq!(control.deletes.load(Ordering::SeqCst), 0);
    replacement.stop()?;
    fixture.finish().await
}
