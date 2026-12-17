use super::*;
use crate::adapter::CheckpointError;
use crate::adapter::test_support::{lease_request, spec_parts};
use crate::config::{BaseRootfs, FirecrackerBinary, KernelImage, StateDir};
use trogon_sandbox_contract::WorkerCapabilities;

fn worker() -> anyhow::Result<WorkerId> {
    Ok(WorkerId::new("w1")?)
}

fn run_command(execution: serde_json::Value) -> anyhow::Result<RunCommandRequest> {
    let mut body = serde_json::json!({
        "lease_id": "l1",
        "command": ["cat"],
        "timeout_seconds": 5,
    });
    if let (Some(body), serde_json::Value::Object(extra)) = (body.as_object_mut(), execution) {
        body.extend(extra);
    }
    Ok(serde_json::from_value(body)?)
}

#[test]
fn the_heartbeat_reports_this_provider_and_its_live_capacity() -> anyhow::Result<()> {
    let heartbeat = build_heartbeat(&worker()?, 8, 3, crate::profile::PROFILE.clone(), Vec::new());
    assert_eq!(heartbeat.provider, ProviderKind::Firecracker);
    assert_eq!(heartbeat.capacity.max_concurrent_leases, 8);
    assert_eq!(heartbeat.capacity.current_leases, 3);
    assert!(heartbeat.cached_digests.is_empty());
    Ok(())
}

/// The heartbeat a worker publishes claims running checkpoints only when it has a snapshot dir to keep them in:
/// without one a checkpoint would go to the registry unsigned, and restore refuses it (#2858).
#[tokio::test]
async fn the_heartbeat_claims_running_checkpoints_only_with_a_snapshot_dir() -> anyhow::Result<()> {
    let state = tempfile::tempdir()?;
    for snapshots in [false, true] {
        let mut config = crate::FirecrackerConfig::new(
            FirecrackerBinary::new("false"),
            KernelImage::new("/k"),
            BaseRootfs::new(state.path().join("base")),
            StateDir::new(state.path().join(format!("state-{snapshots}"))),
        );
        config.snapshots = snapshots.then(|| crate::config::SnapshotConfig {
            dir: crate::config::SnapshotDir::new(state.path().join("snapshots")),
            keep: std::num::NonZeroUsize::MIN,
        });
        let launcher = Arc::new(crate::process::DirectLauncher::new(config.binary.clone()));
        let provider = FirecrackerProvider::new(config, launcher)?;

        let heartbeat = current_heartbeat(&provider, &worker()?).await;

        let snapshot = &heartbeat.profile.snapshot;
        assert_eq!(
            snapshot.can_checkpoint_running.is_supported(),
            snapshots,
            "snapshot dir: {snapshots}"
        );
        assert!(snapshot.can_snapshot.is_supported() && snapshot.can_restore.is_supported());
        assert!(
            heartbeat
                .capacity
                .capabilities
                .contains(WorkerCapabilities::SUPPORTS_SNAPSHOT | WorkerCapabilities::SUPPORTS_RESTORE)
        );
    }
    Ok(())
}

#[test]
fn verb_subjects_are_scoped_to_the_firecracker_provider() {
    assert_eq!(
        verb_subject("run_command"),
        "sandbox.provider.firecracker.run_command.>"
    );
    assert_eq!(
        verb_subject("write_stdin"),
        "sandbox.provider.firecracker.write_stdin.>"
    );
}

#[test]
fn detached_interactive_stdin_is_accepted() -> anyhow::Result<()> {
    let request = run_command(serde_json::json!({"detached": true, "stdin": "interactive"}))?;
    assert_eq!(run_command_spec_violation(&request), None);
    Ok(())
}

#[test]
fn interactive_stdin_requires_a_detached_command() {
    let attached = run_command(serde_json::json!({"detached": false, "stdin": "interactive"}));
    assert!(attached.is_err(), "{attached:?}");
}

#[test]
fn lease_deadline_is_still_refused() -> anyhow::Result<()> {
    let request = run_command(serde_json::json!({"detached": true, "deadline": "lease"}))?;
    assert!(run_command_spec_violation(&request).is_some());
    Ok(())
}

#[test]
fn required_launch_cancellation_is_refused() -> anyhow::Result<()> {
    let request = run_command(serde_json::json!({"require_launch_cancellation": true}))?;
    assert!(run_command_spec_violation(&request).is_some());
    Ok(())
}

#[test]
fn the_profile_advertises_interactive_stdin() {
    assert!(
        crate::profile::PROFILE
            .isolation
            .supports_interactive_stdin
            .is_supported()
    );
}

/// The reply to a launch that failed with `error`, as the shared serve loop builds it from the host's error.
fn launch_failure(error: anyhow::Error) -> trogon_sandbox_contract::ProviderDispatchReply {
    trogon_sandbox_protocol::targeted_failure_reply(&targeted_host::TargetedDispatchError(error))
}

#[test]
fn dispatch_error_preserves_the_wrapped_ledger_source_and_display() {
    let error =
        targeted_host::TargetedDispatchError(anyhow::Error::from(trogon_sandbox_protocol::AttemptLedgerError::Locked));
    assert!(matches!(
        std::error::Error::source(&error)
            .and_then(|source| source.downcast_ref::<trogon_sandbox_protocol::AttemptLedgerError>()),
        Some(trogon_sandbox_protocol::AttemptLedgerError::Locked)
    ));
    assert_eq!(
        error.to_string(),
        trogon_sandbox_protocol::AttemptLedgerError::Locked.to_string()
    );
    let contextual =
        anyhow::Error::from(trogon_sandbox_protocol::AttemptLedgerError::Locked).context("launch allocation");
    let expected = format!("{contextual:#}");
    let contextual = targeted_host::TargetedDispatchError(contextual);
    assert_eq!(format!("{contextual:#}"), expected);
}

/// A ledger failure raised inside the allocation closure, as `lease_dispatch` returns it.
fn allocation_failure(ledger: trogon_sandbox_protocol::AttemptLedgerError) -> anyhow::Error {
    anyhow::Error::from(ledger)
}

#[test]
fn a_transient_ledger_failure_inside_the_launch_is_unavailable() {
    let reply = launch_failure(allocation_failure(trogon_sandbox_protocol::AttemptLedgerError::Locked));
    assert!(
        matches!(
            reply,
            trogon_sandbox_contract::ProviderDispatchReply::Unavailable { .. }
        ),
        "{reply:?}"
    );
}

#[test]
fn a_ledger_outcome_inside_the_launch_is_a_launch_failure() {
    let reply = launch_failure(allocation_failure(
        trogon_sandbox_protocol::AttemptLedgerError::AlreadyStarted,
    ));
    assert!(
        matches!(
            reply,
            trogon_sandbox_contract::ProviderDispatchReply::LaunchFailed { .. }
        ),
        "{reply:?}"
    );
}

/// A dispatch reaches the provider through the shared serve loop, with its lifecycle published around the launch: an
/// untargeted one is refused by the provider with the reason, and its lease is reported started and then failed.
#[tokio::test]
async fn an_untargeted_dispatch_is_refused_with_its_lifecycle_published() -> crate::adapter::test_support::TestResult {
    let nats = trogon_nats::test_support::CoreTestServer::start().await;
    let client = async_nats::connect(format!("nats://{}", nats.address())).await?;
    let state = tempfile::tempdir()?;
    let mut config = crate::FirecrackerConfig::new(
        FirecrackerBinary::new("false"),
        KernelImage::new("/k"),
        BaseRootfs::new(state.path().join("base")),
        StateDir::new(state.path()),
    );
    config.default_image = trogon_sandbox_oci::OciImageRef::parse_unqualified("guest:1");
    let launcher = Arc::new(crate::process::DirectLauncher::new(config.binary.clone()));
    let provider = Arc::new(FirecrackerProvider::new(config, launcher)?);
    let ledger = Arc::clone(provider.dispatch_ledger().await?);
    let worker_id = ledger.worker_id().clone();
    let lease = LeaseId::new("lease-1");
    let mut lifecycle = client.subscribe(lifecycle_subject(&lease)).await?;
    let host = targeted_host::FirecrackerTargetedHost {
        provider,
        ledger,
        js: jetstream::new(client.clone()),
    };
    let cancel = CancellationToken::new();
    let serving = trogon_sandbox_protocol::serve_targeted(&client, host, &cancel).await?;
    trogon_nats::test_support::confirm_subscribed(&client).await?;

    let payload = serde_json::json!({
        "lease_id": lease.as_str(),
        "request": lease_request(spec_parts("guest:1", 256, 10)?, "k")?,
    });
    let reply = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        client.request(
            subjects::worker_dispatch(ProviderKind::Firecracker, &worker_id),
            serde_json::to_vec(&payload)?.into(),
        ),
    )
    .await??;

    let reply: trogon_sandbox_contract::ProviderDispatchReply = serde_json::from_slice(&reply.payload)?;
    let trogon_sandbox_contract::ProviderDispatchReply::LaunchFailed { provider_error } = &reply else {
        return Err(format!("expected a launch failure, got {reply:?}").into());
    };
    assert!(
        provider_error.contains("targeted dispatch identity is required"),
        "{provider_error}"
    );
    let mut events = Vec::new();
    for _ in 0..2 {
        let message = tokio::time::timeout(std::time::Duration::from_secs(10), lifecycle.next())
            .await?
            .ok_or("the lifecycle subscription closed")?;
        events.push(serde_json::from_slice::<LifecycleEvent>(&message.payload)?);
    }
    assert!(matches!(events[0], LifecycleEvent::Started { .. }), "{events:?}");
    assert!(matches!(events[1], LifecycleEvent::Failed { .. }), "{events:?}");
    cancel.cancel();
    serving.drain(std::time::Duration::from_secs(10)).await;
    Ok(())
}

#[tokio::test]
async fn a_lost_lease_publishes_only_its_failed_lifecycle_event() -> anyhow::Result<()> {
    let server = trogon_nats::test_support::JetStreamTestServer::start().await;
    let client = server.client().await;
    let lease = LeaseId::new("lost-lease");
    let mut lifecycle = client.subscribe(lifecycle_subject(&lease)).await?;
    let mut cancels = client.subscribe(subjects::lease_cancel(&lease)).await?;
    trogon_nats::test_support::confirm_subscribed(&client).await?;

    NatsLeaseLossEvents::new(jetstream::new(client.clone()))
        .lost(&lease, &LeaseLoss::WorkerStopped)
        .await;

    let event = tokio::time::timeout(std::time::Duration::from_secs(10), lifecycle.next())
        .await?
        .ok_or_else(|| anyhow::anyhow!("the lifecycle subscription ended"))?;
    assert!(matches!(
        serde_json::from_slice::<LifecycleEvent>(&event.payload)?,
        LifecycleEvent::Failed { .. }
    ));
    client.flush().await?;
    let cancel = tokio::time::timeout(std::time::Duration::from_millis(300), cancels.next()).await;
    assert!(
        cancel.is_err(),
        "a lost lease is reported through the authority check, not a cancel"
    );
    Ok(())
}

/// A checkpoint that cannot succeed is reported as such, so a caller that retries `Transient` does not retry it
/// (#2867). Each `CheckpointError` goes out with the class `to_wire` gives it.
#[test]
fn each_checkpoint_error_is_exported_with_its_own_class() {
    let cases = [
        (
            CheckpointError::NotHeld,
            SnapshotExportError::Permanent {
                message: "this worker does not hold the lease".into(),
            },
        ),
        (
            CheckpointError::Failed("disk full".into()),
            SnapshotExportError::Permanent {
                message: "checkpointing the microVM failed: disk full".into(),
            },
        ),
        (
            CheckpointError::Unsupported("no store".into()),
            SnapshotExportError::Unsupported {
                message: "no store".into(),
            },
        ),
    ];
    for (error, expected) in cases {
        assert_eq!(export_error(&anyhow::Error::from(error)), expected);
    }
}

#[test]
fn an_export_failure_with_no_class_stays_transient() {
    assert_eq!(
        export_error(&anyhow::anyhow!("nats timed out")),
        SnapshotExportError::Transient {
            message: "nats timed out".into()
        }
    );
}
