#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! The lease pipeline end to end over fake ports: every phase, every way out, and the durability
//! rules around the workload the worker owns on the host.

mod support;

use std::sync::atomic::Ordering;
use std::time::Duration;

use trogon_sandbox_contract::{
    CancelIntent, DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseId, LifecycleEvent, OutputStream,
    ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind, SandboxPhase, TenantId,
};
use trogon_sandbox_protocol::Provider;
use trogon_sandbox_wasmcloud_worker::{WasmcloudDispatchError, WasmcloudLeaseError, WorkloadName, WorkloadState};

use support::{Gate, NAMESPACE, RigBuilder, Script, TestResult, request};

fn ok() -> Script {
    Script::Ok {
        stdout: "hello\nworld",
        stderr: "warn\n",
    }
}

/// The error a failed lease carried, so tests match variants instead of messages.
fn lease_error(error: trogon_sandbox_protocol::ProviderError) -> Result<Box<WasmcloudLeaseError>, String> {
    match error {
        trogon_sandbox_protocol::ProviderError::Backend(source) => source
            .downcast::<trogon_sandbox_wasmcloud_worker::WasmcloudDispatchError>()
            .map_err(|_| "not a dispatch error".to_string())
            .and_then(|error| match *error {
                trogon_sandbox_wasmcloud_worker::WasmcloudDispatchError::Lease(lease) => Ok(Box::new(lease)),
                other => Err(other.to_string()),
            }),
        other => Err(other.to_string()),
    }
}

fn payload(
    rig: &support::Rig,
    lease: &str,
    attempt: &str,
) -> Result<ProviderDispatchPayload, Box<dyn std::error::Error>> {
    Ok(ProviderDispatchPayload {
        lease_id: LeaseId::new(lease),
        request: request()?,
        correlation_id: None,
        resolved_drives: Vec::new(),
        target: Some(DispatchTarget {
            worker_id: rig.provider.dispatch_ledger().worker_id().clone(),
            attempt_id: DispatchAttemptId::new(attempt.to_string())?,
            epoch: None,
        }),
    })
}

async fn settled(rig: &support::Rig) {
    for _ in 0..200 {
        if rig.provider.occupied().await == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the provider never settled");
}

#[tokio::test]
async fn a_lease_runs_the_guest_once_and_reports_the_lifecycle() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(ok()).build(dir.path())?;

    let lease = rig.provider.lease(&request()?, &LeaseId::new("lease-ok")).await?;

    assert!(lease.sandbox_id.as_str().starts_with("lease-lease-ok-a"));
    assert_eq!(rig.invoker.invocations.load(Ordering::SeqCst), 1);
    assert_eq!(rig.invoker.deadlines.lock().unwrap()[0], Duration::from_secs(7));
    assert!(rig.host.names().is_empty(), "the workload is deleted");
    assert_eq!(rig.host.deletes.load(Ordering::SeqCst), 1);
    let events = rig.events.events();
    assert!(matches!(events.first(), Some(LifecycleEvent::Started { .. })));
    assert!(rig.events.completed());
    let phases: Vec<SandboxPhase> = events
        .iter()
        .filter_map(|e| match e {
            LifecycleEvent::PhaseStarted { phase, .. } => Some(*phase),
            _ => None,
        })
        .collect();
    assert_eq!(
        phases,
        [
            SandboxPhase::Allocate,
            SandboxPhase::BootRuntime,
            SandboxPhase::Execute,
            SandboxPhase::Reclaim
        ]
    );
    assert!(
        rig.events.has(
            |e| matches!(e, LifecycleEvent::Output { stream: OutputStream::Stdout, text } if text == "hello\nworld")
        )
    );
    assert!(
        rig.events
            .has(|e| matches!(e, LifecycleEvent::Output { stream: OutputStream::Stderr, text } if text == "warn\n"))
    );
    assert!(
        rig.publisher.published.lock().unwrap()[0].starts_with("trogon-sandbox/lease-"),
        "the image goes to a two segment repository"
    );
    Ok(())
}

#[tokio::test]
async fn every_attempt_gets_its_own_run_token() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(ok()).build(dir.path())?;
    rig.provider.lease(&request()?, &LeaseId::new("lease-a")).await?;
    rig.provider.lease(&request()?, &LeaseId::new("lease-b")).await?;
    let tokens = rig.invoker.tokens.lock().unwrap().clone();
    assert_eq!(tokens.len(), 2);
    assert_ne!(tokens[0], tokens[1]);
    assert!(tokens.iter().all(|token| token.len() >= 32));
    Ok(())
}

#[tokio::test]
async fn a_guest_that_returns_err_fails_the_lease_and_deletes_the_workload() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(Script::GuestErr).build(dir.path())?;

    let error = rig
        .provider
        .lease(&request()?, &LeaseId::new("lease-err"))
        .await
        .expect_err("the guest failed");

    assert!(matches!(*lease_error(error)?, WasmcloudLeaseError::GuestFailed));
    assert!(rig.events.failed());
    assert!(rig.host.names().is_empty());
    assert!(
        rig.events
            .has(|e| matches!(e, LifecycleEvent::Output { stream: OutputStream::Stderr, text } if text == "boom\n"))
    );
    Ok(())
}

#[tokio::test]
async fn a_guest_trap_fails_the_lease_and_deletes_the_workload() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(Script::Trap).build(dir.path())?;

    let error = rig
        .provider
        .lease(&request()?, &LeaseId::new("lease-trap"))
        .await
        .expect_err("the guest trapped");

    assert!(matches!(*lease_error(error)?, WasmcloudLeaseError::Invoke(_)));
    assert!(rig.events.failed());
    assert!(rig.host.names().is_empty());
    Ok(())
}

#[tokio::test]
async fn a_timeout_deletes_the_workload_before_it_is_reported() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(Script::TimedOut).build(dir.path())?;

    let error = rig
        .provider
        .lease(&request()?, &LeaseId::new("lease-slow"))
        .await
        .expect_err("the guest ran out of time");

    assert!(matches!(
        *lease_error(error)?,
        WasmcloudLeaseError::TimedOut(deadline) if deadline == Duration::from_secs(7)
    ));
    assert!(rig.host.names().is_empty());
    assert!(rig.events.failed());
    assert_eq!(rig.retired().len(), 1, "the published image is deleted on a timeout");
    Ok(())
}

async fn cancel_at(rig: &support::Rig, gate: &Gate, lease: &str) -> TestResult {
    let provider = rig.provider.clone();
    let request = request()?;
    let id = LeaseId::new(lease);
    let running = tokio::spawn({
        let id = id.clone();
        async move { provider.lease(&request, &id).await }
    });
    gate.reached().await;
    rig.provider.cancel(&id).await?;
    let error = running.await?.expect_err("the lease was cancelled");
    assert!(matches!(*lease_error(error)?, WasmcloudLeaseError::Cancelled));
    assert!(rig.events.cancelled());
    assert!(!rig.events.failed());
    assert!(rig.host.names().is_empty(), "no workload outlives a cancel");
    settled(rig).await;
    let publish_started = !rig.publisher.published.lock().unwrap().is_empty();
    assert_eq!(!rig.retired().is_empty(), publish_started);
    Ok(())
}

#[tokio::test]
async fn a_cancel_while_the_guest_is_pulled_settles_cancelled() -> TestResult {
    let dir = tempfile::tempdir()?;
    let gate = Gate::armed();
    let mut builder = RigBuilder::new(ok());
    builder.guests.gate = Some(gate.clone());
    let rig = builder.build(dir.path())?;
    cancel_at(&rig, &gate, "lease-c1").await?;
    assert_eq!(rig.host.applies.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn a_cancel_while_the_image_is_published_settles_cancelled() -> TestResult {
    let dir = tempfile::tempdir()?;
    let gate = Gate::armed();
    let mut builder = RigBuilder::new(ok());
    builder.publisher.gate = Some(gate.clone());
    let rig = builder.build(dir.path())?;
    cancel_at(&rig, &gate, "lease-c2").await?;
    assert_eq!(rig.host.applies.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn a_cancel_while_the_workload_is_applied_deletes_what_the_host_took() -> TestResult {
    let dir = tempfile::tempdir()?;
    let gate = Gate::armed();
    let mut builder = RigBuilder::new(ok());
    builder.apply_gate = Some(gate.clone());
    let rig = builder.build(dir.path())?;
    cancel_at(&rig, &gate, "lease-c3").await?;
    assert!(rig.host.deletes.load(Ordering::SeqCst) >= 1);
    assert_eq!(rig.invoker.invocations.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn a_cancel_while_the_workload_starts_deletes_it() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(ok()).build(dir.path())?;
    *rig.host.state.lock().unwrap() = WorkloadState::Pending;
    let provider = rig.provider.clone();
    let request = request()?;
    let id = LeaseId::new("lease-c4");
    let running = tokio::spawn({
        let id = id.clone();
        async move { provider.lease(&request, &id).await }
    });
    for _ in 0..200 {
        if !rig.host.names().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    rig.provider.cancel(&id).await?;
    let error = running.await?.expect_err("cancelled");
    assert!(matches!(*lease_error(error)?, WasmcloudLeaseError::Cancelled));
    assert!(rig.host.names().is_empty());
    assert_eq!(rig.invoker.invocations.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn a_cancel_while_the_guest_runs_drops_the_invoke_and_deletes_the_workload() -> TestResult {
    let dir = tempfile::tempdir()?;
    let gate = Gate::armed();
    let mut builder = RigBuilder::new(Script::Hang);
    builder.invoker.gate = Some(gate.clone());
    let rig = builder.build(dir.path())?;
    gate.release();
    let provider = rig.provider.clone();
    let request = request()?;
    let id = LeaseId::new("lease-c5");
    let running = tokio::spawn({
        let id = id.clone();
        async move { provider.lease(&request, &id).await }
    });
    for _ in 0..200 {
        if rig.invoker.invocations.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(rig.host.names().len(), 1, "the workload runs while the guest does");
    rig.provider.cancel(&id).await?;
    let error = running.await?.expect_err("cancelled");
    assert!(matches!(*lease_error(error)?, WasmcloudLeaseError::Cancelled));
    assert!(rig.events.cancelled());
    assert!(rig.host.names().is_empty());
    settled(&rig).await;
    Ok(())
}

#[tokio::test]
async fn a_redelivery_finds_its_own_workload_and_adopts_it() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(ok()).build(dir.path())?;
    let dispatch = payload(&rig, "lease-redo", "attempt1")?;
    let name = WorkloadName::for_attempt("lease-redo", "attempt1");
    // The first delivery got as far as the host taking the workload.
    rig.seed_owned(name.as_str(), "lease-redo", "attempt1");

    let lease = rig.provider.lease_dispatch(&dispatch).await?;

    assert_eq!(lease.sandbox_id.as_str(), name.as_str());
    assert_eq!(rig.invoker.invocations.load(Ordering::SeqCst), 1);
    assert!(rig.host.names().is_empty());
    Ok(())
}

#[tokio::test]
async fn a_workload_another_attempt_owns_is_never_touched() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(ok()).build(dir.path())?;
    let dispatch = payload(&rig, "lease-foreign", "attempt1")?;
    let name = WorkloadName::for_attempt("lease-foreign", "attempt1");
    rig.seed_owned(name.as_str(), "lease-foreign", "someone-else");

    let error = rig.provider.lease_dispatch(&dispatch).await.expect_err("not ours");

    assert!(matches!(
        error,
        trogon_sandbox_wasmcloud_worker::WasmcloudDispatchError::Lease(WasmcloudLeaseError::ForeignWorkload(_))
    ));
    assert_eq!(
        rig.host.names(),
        [name.as_str().to_string()],
        "the foreign workload stays"
    );
    assert_eq!(rig.host.applies.load(Ordering::SeqCst), 0);
    assert_eq!(rig.invoker.invocations.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn a_redelivery_after_an_ambiguous_invoke_never_runs_the_guest_again() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(Script::Ambiguous).build(dir.path())?;
    let dispatch = payload(&rig, "lease-amb", "attempt1")?;

    let first = rig.provider.lease_dispatch(&dispatch).await.expect_err("ambiguous");
    assert!(matches!(
        first,
        trogon_sandbox_wasmcloud_worker::WasmcloudDispatchError::Lease(WasmcloudLeaseError::Ambiguous(_))
    ));
    assert!(
        rig.host.names().is_empty(),
        "the workload is deleted even when the outcome is unknown"
    );

    *rig.invoker.script.lock().unwrap() = ok();
    let second = rig.provider.lease_dispatch(&dispatch).await;
    assert!(second.is_err(), "the attempt is not run again");
    assert_eq!(rig.invoker.invocations.load(Ordering::SeqCst), 1);
    assert_eq!(rig.host.applies.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn a_lost_start_reply_does_not_lose_the_workload() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(ok()).build(dir.path())?;
    *rig.host.lose_apply_reply.lock().unwrap() = true;

    rig.provider.lease(&request()?, &LeaseId::new("lease-lost")).await?;

    assert_eq!(rig.host.applies.load(Ordering::SeqCst), 1, "the apply is not repeated");
    assert_eq!(rig.invoker.invocations.load(Ordering::SeqCst), 1);
    assert!(
        rig.host.names().is_empty(),
        "the workload the reply never confirmed is still deleted"
    );
    Ok(())
}

#[tokio::test]
async fn two_leases_compete_for_one_slot() -> TestResult {
    let dir = tempfile::tempdir()?;
    let gate = Gate::armed();
    let mut builder = RigBuilder::new(Script::Hang);
    builder.max_leases = 1;
    builder.invoker.gate = Some(gate.clone());
    let rig = builder.build(dir.path())?;
    gate.release();
    let provider = rig.provider.clone();
    let first_request = request()?;
    let first = tokio::spawn(async move { provider.lease(&first_request, &LeaseId::new("lease-first")).await });
    for _ in 0..200 {
        if rig.provider.occupied().await == 1 && rig.invoker.invocations.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let refused = rig
        .provider
        .lease(&request()?, &LeaseId::new("lease-second"))
        .await
        .expect_err("no slot is free");
    assert!(matches!(
        *lease_error(refused)?,
        WasmcloudLeaseError::AtCapacity { max: 1 }
    ));

    rig.provider.cancel(&LeaseId::new("lease-first")).await?;
    first.await?.expect_err("the first was cancelled");
    settled(&rig).await;

    *rig.invoker.script.lock().unwrap() = ok();
    rig.provider.lease(&request()?, &LeaseId::new("lease-third")).await?;
    Ok(())
}

#[tokio::test]
async fn a_workload_whose_delete_is_unconfirmed_keeps_holding_its_slot() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut builder = RigBuilder::new(ok());
    builder.max_leases = 1;
    let rig = builder.build(dir.path())?;
    *rig.host.fail_deletes.lock().unwrap() = true;

    let error = rig
        .provider
        .lease(&request()?, &LeaseId::new("lease-stuck"))
        .await
        .expect_err("the delete could not be confirmed");
    assert!(matches!(*lease_error(error)?, WasmcloudLeaseError::Reclaim { .. }));
    assert_eq!(
        rig.provider.occupied().await,
        1,
        "the slot is held until the delete is confirmed"
    );

    let refused = rig
        .provider
        .lease(&request()?, &LeaseId::new("lease-next"))
        .await
        .expect_err("the slot is held");
    assert!(matches!(*lease_error(refused)?, WasmcloudLeaseError::AtCapacity { .. }));

    *rig.host.fail_deletes.lock().unwrap() = false;
    rig.provider.retry_stuck().await;
    assert!(rig.host.names().is_empty());
    assert_eq!(rig.provider.occupied().await, 0);
    rig.provider.cancel(&LeaseId::new("lease-stuck")).await?;
    assert_eq!(rig.provider.occupied().await, 0);
    Ok(())
}

#[tokio::test]
async fn reconciliation_deletes_only_annotated_workloads_of_its_namespace() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(ok()).build(dir.path())?;
    let ours = [
        ("trogon.sandbox/worker", rig.worker_id.as_str()),
        ("trogon.sandbox/lease", "old"),
        ("trogon.sandbox/attempt", "a1"),
    ];
    rig.host.seed(NAMESPACE, "lease-old-a1", &ours);
    rig.host.seed(NAMESPACE, "lease-old-a2", &ours);
    rig.host.seed(NAMESPACE, "someone-elses", &[]);
    rig.host.seed("other-namespace", "lease-old-a3", &ours);

    let report = rig.provider.reconcile().await?;

    assert_eq!(report.deleted.len(), 2);
    assert!(report.stuck.is_empty());
    let mut names = rig.host.names();
    names.sort();
    assert_eq!(names, ["lease-old-a3", "someone-elses"]);
    Ok(())
}

#[tokio::test]
async fn reconciliation_leaves_the_workloads_of_other_workers_alone() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(ok()).build(dir.path())?;
    rig.seed_owned("lease-mine-a1", "mine", "a1");
    let theirs = [
        ("trogon.sandbox/worker", "some-other-worker"),
        ("trogon.sandbox/lease", "theirs"),
        ("trogon.sandbox/attempt", "a1"),
    ];
    rig.host.seed(NAMESPACE, "lease-theirs-a1", &theirs);

    let report = rig.provider.reconcile().await?;

    assert_eq!(report.deleted, ["lease-mine-a1"]);
    assert_eq!(report.foreign, 1);
    assert_eq!(rig.host.names(), ["lease-theirs-a1"]);
    Ok(())
}

#[tokio::test]
async fn a_stale_workload_that_will_not_delete_holds_capacity_until_it_does() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut builder = RigBuilder::new(ok());
    builder.max_leases = 1;
    let rig = builder.build(dir.path())?;
    rig.seed_owned("lease-old-a1", "old", "a1");
    *rig.host.fail_deletes.lock().unwrap() = true;

    let report = rig.provider.reconcile().await?;
    assert_eq!(report.stuck, ["lease-old-a1"]);
    assert_eq!(rig.provider.occupied().await, 1);

    *rig.host.fail_deletes.lock().unwrap() = false;
    rig.provider.retry_stuck().await;
    assert_eq!(rig.provider.occupied().await, 0);
    assert!(rig.host.names().is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_between_publish_and_apply_leaves_nothing_behind() -> TestResult {
    let dir = tempfile::tempdir()?;
    let host = std::sync::Arc::new(support::FakeHost::default());
    let gate = Gate::armed();
    let first = {
        let (host, path, gate) = (host.clone(), dir.path().to_path_buf(), gate.clone());
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            let run = || -> TestResult {
                // The first process dies at the publish, as the last thing before the apply.
                let mut builder = RigBuilder::new(ok());
                builder.publisher.gate = Some(gate.clone());
                let rig = builder.build_on(host, &path)?;
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .enable_all()
                    .build()?;
                let (provider, request) = (rig.provider.clone(), request()?);
                runtime.block_on(async {
                    tokio::spawn(async move { provider.lease(&request, &LeaseId::new("lease-crash")).await });
                    gate.reached().await;
                });
                drop(rig);
                // Dropping the runtime drops the run where it stands, with nothing reclaimed.
                runtime.shutdown_timeout(Duration::from_secs(5));
                Ok(())
            };
            run().map_err(|error| error.to_string())
        })
    };
    first
        .await?
        .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;
    assert!(host.names().is_empty(), "nothing was applied before the crash");

    // The next process opens the same ledger and sees the host as it was left.
    let restarted = RigBuilder::new(ok()).build_on(host.clone(), dir.path());
    let restarted = match restarted {
        Ok(rig) => rig,
        Err(error) => return Err(error),
    };
    let report = restarted.provider.reconcile().await?;
    assert!(report.deleted.is_empty());
    assert_eq!(restarted.retired().len(), 1);
    assert_eq!(restarted.provider.occupied().await, 0);
    restarted
        .provider
        .lease(&request()?, &LeaseId::new("lease-after"))
        .await?;
    assert!(host.names().is_empty());
    Ok(())
}

#[tokio::test]
async fn the_composed_image_digest_is_the_boot_evidence() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(ok()).build(dir.path())?;

    rig.provider.lease(&request()?, &LeaseId::new("lease-digest")).await?;

    let detail = rig
        .events
        .events()
        .into_iter()
        .find_map(|e| match e {
            LifecycleEvent::PhaseStarted {
                phase: SandboxPhase::BootRuntime,
                detail,
            } => detail,
            _ => None,
        })
        .expect("the boot phase carries a detail");
    assert!(detail.starts_with("image sha256:"), "{detail}");
    Ok(())
}

#[tokio::test]
async fn a_finished_lease_deletes_its_published_image() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(ok()).build(dir.path())?;

    rig.provider.lease(&request()?, &LeaseId::new("lease-retire")).await?;

    let retired = rig.retired();
    assert_eq!(retired.len(), 1);
    assert!(retired[0].starts_with("trogon-sandbox/lease-"), "{retired:?}");
    Ok(())
}

#[tokio::test]
async fn a_registry_that_will_not_delete_never_fails_the_lease() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(ok()).build(dir.path())?;
    *rig.images.unsupported.lock().unwrap() = true;

    rig.provider.lease(&request()?, &LeaseId::new("lease-405")).await?;

    assert_eq!(rig.retired().len(), 1, "the delete was tried");
    assert!(rig.events.completed());
    Ok(())
}

#[tokio::test]
async fn a_host_that_cannot_list_reconciles_from_the_ledger() -> TestResult {
    let dir = tempfile::tempdir()?;
    let host = std::sync::Arc::new(support::FakeHost::default());
    *host.fail_deletes.lock().unwrap() = true;
    // The first process loses its workload: the delete is never confirmed.
    let first = RigBuilder::new(ok()).build_on(host.clone(), dir.path())?;
    first
        .provider
        .lease(&request()?, &LeaseId::new("lease-left"))
        .await
        .expect_err("the delete failed");
    assert_eq!(host.names().len(), 1, "the workload is left on the host");
    drop(first);

    *host.fail_deletes.lock().unwrap() = false;
    *host.list_unsupported.lock().unwrap() = true;
    let restarted = RigBuilder::new(ok()).build_on(host.clone(), dir.path())?;
    let report = restarted.provider.reconcile().await?;

    assert_eq!(report.source, trogon_sandbox_wasmcloud_worker::ReconcileSource::Ledger);
    assert_eq!(report.deleted.len(), 1);
    assert_eq!(restarted.provider.occupied().await, 0);
    assert!(host.names().is_empty());
    Ok(())
}

fn cleanup_for(payload: &ProviderDispatchPayload) -> ProviderCleanupRequest {
    ProviderCleanupRequest {
        identity: LeaseAttemptIdentity {
            lease_id: payload.lease_id.clone(),
            provider: ProviderKind::Wasmcloud,
            target: payload.target.clone().expect("target"),
        },
        intent: CancelIntent::Release,
    }
}

#[tokio::test]
async fn another_tenant_cannot_cancel_an_active_attempt() -> TestResult {
    let dir = tempfile::tempdir()?;
    let gate = Gate::armed();
    let mut builder = RigBuilder::new(ok());
    builder.invoker.gate = Some(gate.clone());
    let rig = builder.build(dir.path())?;
    let payload = payload(&rig, "lease-tenant-check", "1")?;
    let cleanup = cleanup_for(&payload);
    let tenant = payload.request.tenant.clone();
    let provider = rig.provider.clone();
    let run = tokio::spawn(async move { provider.lease_dispatch(&payload).await });
    gate.reached().await;

    let wrong = TenantId::new("different-tenant")?;
    let response = rig.provider.cleanup_dispatch(&cleanup, &wrong).await;
    assert_eq!(response, trogon_sandbox_protocol::refused_cleanup(&cleanup));
    assert_eq!(rig.host.names().len(), 1);
    assert!(!run.is_finished());
    gate.release();
    run.await??;
    assert!(rig.events.completed());
    assert!(matches!(
        rig.provider.cleanup_dispatch(&cleanup, &tenant).await,
        ProviderCleanupResponse::Cleaned { .. }
    ));
    Ok(())
}

#[tokio::test]
async fn cleanup_marker_precedes_a_late_registration() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(ok()).build(dir.path())?;
    let payload = payload(&rig, "late-registration", "1")?;
    let cleanup = cleanup_for(&payload);
    let tenant = payload.request.tenant.clone();
    let ledger = rig.provider.dispatch_ledger().clone();
    let gate = Gate::armed();
    let dispatch = tokio::spawn({
        let (gate, identity, tenant) = (gate.clone(), cleanup.identity.clone(), tenant.clone());
        async move {
            ledger
                .dispatch(&identity, &tenant, || async {
                    gate.pass().await;
                    Err::<trogon_sandbox_contract::ProviderLease, trogon_sandbox_protocol::AttemptLedgerError>(
                        trogon_sandbox_protocol::AttemptLedgerError::CancelledDuringAllocation,
                    )
                })
                .await
        }
    });
    gate.reached().await;
    let cleanup_task = tokio::spawn({
        let provider = rig.provider.clone();
        let cleanup = cleanup.clone();
        async move { provider.cleanup_dispatch(&cleanup, &tenant).await }
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if rig
                .provider
                .dispatch_ledger()
                .try_states()
                .await
                .expect("states")
                .iter()
                .any(|state| state.phase == trogon_sandbox_protocol::AttemptPhase::CleanupRequested)
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await?;
    gate.release();
    assert!(dispatch.await?.is_err());
    assert!(matches!(cleanup_task.await?, ProviderCleanupResponse::Cleaned { .. }));
    assert!(matches!(
        rig.provider.lease_dispatch(&payload).await,
        Err(WasmcloudDispatchError::Ledger(
            trogon_sandbox_protocol::AttemptLedgerError::Cancelled
        ))
    ));
    assert_eq!(rig.guests.fetches.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn unreadable_ledger_never_advertises_free_capacity() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut builder = RigBuilder::new(ok());
    builder.max_leases = 1;
    let rig = builder.build(dir.path())?;
    std::fs::rename(&rig.ledger_path, dir.path().join("moved-ledger"))?;
    assert_eq!(rig.provider.occupied().await, 1);
    assert!(matches!(
        rig.provider.lease_dispatch(&payload(&rig, "broken-ledger", "1")?).await,
        Err(WasmcloudDispatchError::Ledger(_))
    ));
    assert_eq!(rig.guests.fetches.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn a_cancelled_start_is_deleted_even_if_it_commits_after_the_first_delete() -> TestResult {
    let dir = tempfile::tempdir()?;
    let gate = Gate::armed();
    let host = std::sync::Arc::new(support::FakeHost {
        late_apply_gate: Some(gate.clone()),
        ..Default::default()
    });
    let rig = RigBuilder::new(ok()).build_on(host.clone(), dir.path())?;
    let payload = payload(&rig, "late-apply", "1")?;
    let cleanup = cleanup_for(&payload);
    let tenant = payload.request.tenant.clone();
    let provider = rig.provider.clone();
    let run = tokio::spawn(async move { provider.lease_dispatch(&payload).await });
    gate.reached().await;
    let provider = rig.provider.clone();
    let cleanup = tokio::spawn(async move { provider.cleanup_dispatch(&cleanup, &tenant).await });
    tokio::time::timeout(Duration::from_secs(1), async {
        while host.deletes.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    gate.release();
    assert!(matches!(cleanup.await?, ProviderCleanupResponse::Cleaned { .. }));
    assert!(run.await?.is_err());
    assert!(host.names().is_empty());
    assert_eq!(host.deletes.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn a_runaway_wash_guest_holds_capacity_until_the_host_restarts() -> TestResult {
    let dir = tempfile::tempdir()?;
    let host = std::sync::Arc::new(support::FakeHost::default());
    *host.heartbeat_start.lock().unwrap() = Some("start-1".to_owned());
    let mut builder = RigBuilder::new(Script::TimedOut);
    builder.max_leases = 1;
    let rig = builder.build_on(host.clone(), dir.path())?;
    let payload = payload(&rig, "runaway", "1")?;
    let cleanup = cleanup_for(&payload);
    let tenant = payload.request.tenant.clone();
    assert!(rig.provider.lease_dispatch(&payload).await.is_err());
    assert!(matches!(
        rig.provider.cleanup_dispatch(&cleanup, &tenant).await,
        ProviderCleanupResponse::Cleaned { .. }
    ));
    assert!(host.names().is_empty());
    assert_eq!(rig.provider.occupied().await, 1);
    *host.heartbeat_start.lock().unwrap() = Some("start-2".to_owned());
    assert_eq!(rig.provider.occupied().await, 0);
    Ok(())
}

#[tokio::test]
async fn shutdown_drains_admitted_work_and_refuses_late_attempts() -> TestResult {
    let dir = tempfile::tempdir()?;
    let gate = Gate::armed();
    let mut builder = RigBuilder::new(ok());
    builder.invoker.gate = Some(gate.clone());
    let rig = builder.build(dir.path())?;
    let running = payload(&rig, "running-at-shutdown", "1")?;
    let provider = rig.provider.clone();
    let task = tokio::spawn(async move { provider.lease_dispatch(&running).await });
    gate.reached().await;
    rig.provider.shutdown().await;
    assert!(rig.host.names().is_empty());
    assert!(task.await?.is_err());
    assert!(matches!(
        rig.provider.lease_dispatch(&payload(&rig, "late", "2")?).await,
        Err(WasmcloudDispatchError::Lease(WasmcloudLeaseError::ShuttingDown))
    ));
    assert_eq!(rig.invoker.invocations.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn a_pending_host_call_cannot_outlast_the_attempt_ttl() -> TestResult {
    let dir = tempfile::tempdir()?;
    let gate = Gate::armed();
    let host = std::sync::Arc::new(support::FakeHost {
        get_gate: Some(gate),
        ..Default::default()
    });
    let rig = RigBuilder::new(ok()).build_on(host, dir.path())?;
    let mut payload = payload(&rig, "host-deadline", "1")?;
    payload.request.ttl_seconds = 1;
    let result = tokio::time::timeout(Duration::from_millis(1750), rig.provider.lease_dispatch(&payload)).await?;
    assert!(matches!(
        result,
        Err(WasmcloudDispatchError::Lease(
            WasmcloudLeaseError::AttemptDeadline | WasmcloudLeaseError::StartTimeout(_)
        ))
    ));
    assert_eq!(rig.invoker.invocations.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn a_slow_pull_cannot_outlast_the_attempt_ttl() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut builder = RigBuilder::new(ok());
    builder.guests.gate = Some(Gate::armed());
    let rig = builder.build(dir.path())?;
    let mut payload = payload(&rig, "pull-deadline", "1")?;
    payload.request.ttl_seconds = 1;
    let result = tokio::time::timeout(Duration::from_millis(1750), rig.provider.lease_dispatch(&payload)).await?;
    assert!(matches!(
        result,
        Err(WasmcloudDispatchError::Lease(WasmcloudLeaseError::AttemptDeadline))
    ));
    assert_eq!(rig.host.applies.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn terminal_start_states_fail_without_polling_until_timeout() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(ok()).build(dir.path())?;
    for (index, state) in [
        WorkloadState::Completed,
        WorkloadState::Stopping,
        WorkloadState::NotFound,
    ]
    .into_iter()
    .enumerate()
    {
        *rig.host.state.lock().unwrap() = state.clone();
        let request = payload(&rig, &format!("terminal-{index}"), &format!("terminal-{index}"))?;
        let result = rig.provider.lease_dispatch(&request).await;
        assert!(
            matches!(result, Err(WasmcloudDispatchError::Lease(WasmcloudLeaseError::NotRunning { state: actual })) if actual == String::from(state))
        );
    }
    Ok(())
}

#[tokio::test]
async fn native_options_fail_before_the_guest_is_pulled() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rig = RigBuilder::new(ok()).build(dir.path())?;
    let mut payload = payload(&rig, "native", "1")?;
    payload.request.native = Some(serde_json::json!({}));
    assert!(matches!(
        rig.provider.lease_dispatch(&payload).await,
        Err(WasmcloudDispatchError::NativeOptions(_))
    ));
    assert_eq!(rig.guests.fetches.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn image_retirement_is_retried_after_ledger_cleanup_and_restart() -> TestResult {
    let dir = tempfile::tempdir()?;
    let first = RigBuilder::new(ok()).build(dir.path())?;
    let payload = payload(&first, "retire-after-restart", "1")?;
    let cleanup = cleanup_for(&payload);
    *first.images.unsupported.lock().unwrap() = true;
    first.provider.lease_dispatch(&payload).await?;
    assert!(matches!(
        first.provider.cleanup_dispatch(&cleanup, &payload.request.tenant).await,
        ProviderCleanupResponse::Cleaned { .. }
    ));
    assert_eq!(first.provider.occupied().await, 0);
    let repository = first.retired()[0].clone();
    drop(first);

    let restarted = RigBuilder::new(ok()).build(dir.path())?;
    restarted.provider.reconcile().await?;
    assert_eq!(restarted.retired(), vec![repository]);
    restarted.provider.retry_stuck().await;
    assert_eq!(restarted.retired().len(), 1);
    Ok(())
}

struct BlockingComposer {
    entered: tokio::sync::Notify,
    released: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    exited: tokio::sync::Notify,
}

impl trogon_sandbox_wasmcloud_worker::GuestComposer for BlockingComposer {
    fn compose(
        &self,
        guest: &trogon_sandbox_wasmcloud_worker::CappedGuest,
    ) -> Result<trogon_sandbox_wasmcloud_worker::ComposedComponent, trogon_sandbox_wasmcloud_worker::ComposeError> {
        self.entered.notify_one();
        let _ = self.released.lock().unwrap().recv();
        self.exited.notify_one();
        trogon_sandbox_wasmcloud_worker::GuestComposer::compose(&support::FakeComposer, guest)
    }
}

#[tokio::test]
async fn cancellation_keeps_capacity_while_blocking_composition_is_still_running() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (release, blocked) = std::sync::mpsc::channel();
    let composer = std::sync::Arc::new(BlockingComposer {
        entered: Default::default(),
        released: std::sync::Mutex::new(blocked),
        exited: Default::default(),
    });
    let mut builder = RigBuilder::new(ok());
    builder.composer = composer.clone();
    builder.max_leases = 1;
    let rig = builder.build(dir.path())?;
    let payload = payload(&rig, "blocking", "1")?;
    let cleanup = cleanup_for(&payload);
    let tenant = payload.request.tenant.clone();
    let provider = rig.provider.clone();
    let task = tokio::spawn(async move { provider.lease_dispatch(&payload).await });
    tokio::time::timeout(Duration::from_secs(2), composer.entered.notified()).await?;
    assert!(matches!(
        rig.provider.cleanup_dispatch(&cleanup, &tenant).await,
        ProviderCleanupResponse::Cleaned { .. }
    ));
    assert!(task.await?.is_err());
    let occupied = rig.provider.occupied().await;
    release.send(())?;
    tokio::time::timeout(Duration::from_secs(2), composer.exited.notified()).await?;
    assert_eq!(occupied, 1);
    settled(&rig).await;
    Ok(())
}

#[tokio::test]
async fn evidence_delivery_cannot_block_workload_reclamation() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut builder = RigBuilder::new(ok());
    builder.output_gate = Some(Gate::armed());
    let rig = builder.build(dir.path())?;
    tokio::time::timeout(
        Duration::from_secs(4),
        rig.provider.lease_dispatch(&payload(&rig, "blocked-output", "1")?),
    )
    .await??;
    assert!(rig.host.names().is_empty());
    assert!(rig.events.completed());
    Ok(())
}

#[tokio::test]
async fn a_slow_publish_cannot_outlast_the_attempt_ttl() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut builder = RigBuilder::new(ok());
    builder.publisher.gate = Some(Gate::armed());
    let rig = builder.build(dir.path())?;
    let mut payload = payload(&rig, "publish-deadline", "1")?;
    payload.request.ttl_seconds = 1;
    let result = tokio::time::timeout(Duration::from_millis(1750), rig.provider.lease_dispatch(&payload)).await?;
    assert!(matches!(
        result,
        Err(WasmcloudDispatchError::Lease(WasmcloudLeaseError::AttemptDeadline))
    ));
    assert_eq!(rig.host.applies.load(Ordering::SeqCst), 0);
    assert_eq!(rig.retired().len(), 1);
    Ok(())
}
