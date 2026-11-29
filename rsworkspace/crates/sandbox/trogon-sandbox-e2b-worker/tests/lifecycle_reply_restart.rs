#![cfg(target_os = "linux")]

mod authority_support;
mod ensure_support;
mod native_access_support;
mod native_command_support;
mod native_process_support;
mod restart_support;
mod worker_process_support;

use std::sync::atomic::Ordering;
use std::time::Duration;

use ensure_support::Boxed;
use restart_support::{Fixture, Lease, refuses, snapshot};
use trogon_sandbox_contract::{FreezeAction, ProviderKind, SandboxFreezeRequest, SandboxFreezeResponse};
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
