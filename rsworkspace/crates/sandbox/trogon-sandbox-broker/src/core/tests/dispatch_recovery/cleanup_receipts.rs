use super::*;
use trogon_sandbox_contract::{
    DeleteWorkspaceReservationRequest, DispatchAttemptId, HostMountAccess, LeaseAccounting, LeaseDispatchAttempt,
    LeaseEpoch,
};

const WORKSPACE_SLOT: &str = "/srv/workspaces/slot";

struct SignedWorkspaceCleanup {
    tenant: TenantId,
    verifier: trogon_sandbox_protocol::DispatchVerifier,
    receipt: Mutex<Option<trogon_sandbox_contract::ProviderCleanupRequest>>,
}

#[async_trait::async_trait]
impl crate::bus::BrokerBus for SignedWorkspaceCleanup {
    async fn request(&self, _subject: &str, _payload: Bytes) -> anyhow::Result<Bytes> {
        anyhow::bail!("cleanup must be signed")
    }

    async fn publish(&self, _subject: &str, _payload: Bytes) -> anyhow::Result<()> {
        Ok(())
    }

    async fn request_with_auth(
        &self,
        subject: &str,
        auth: &str,
        payload: Bytes,
        _timeout: Option<Duration>,
    ) -> anyhow::Result<Bytes> {
        let verified = self
            .verifier
            .verify_verb_scope(subject, auth, &payload, false, SystemTime::now())?;
        let request: trogon_sandbox_contract::ProviderCleanupRequest = serde_json::from_slice(&payload)?;
        anyhow::ensure!(verified.scope().tenant == self.tenant, "cleanup tenant mismatch");
        *locked(&self.receipt)? = Some(request.clone());
        Ok(
            serde_json::to_vec(&trogon_sandbox_contract::ProviderCleanupResponse::Cleaned {
                identity: request.identity,
                intent: request.intent,
            })?
            .into(),
        )
    }
}

fn managed_workspace_record(tenant: &TenantId, id: &LeaseId, key: &LeaseRequestKey) -> anyhow::Result<LeaseRecord> {
    let mut record = running_source_record(tenant, id)?;
    record.provider = ProviderKind::DarwinVm;
    record.worker_id = Some(WorkerId::new("darwin-worker")?);
    record.epoch = Some(LeaseEpoch::FIRST);
    record.spec = with_spec_parts(record.spec, |parts| {
        parts.workspace = WorkspaceSource::HostMount {
            path: WORKSPACE_SLOT.into(),
            access: HostMountAccess::ReadWrite,
        };
        parts.snapshot_out = None;
        parts.retention.snapshots = SnapshotCaptureAccess::Refused;
    })?;
    record.dispatch_attempt = Some(LeaseDispatchAttempt {
        required_cpu_time_limit: Default::default(),
        id: DispatchAttemptId::new(format!("attempt-{}", id.as_str()))?,
        epoch: record.epoch,
        idempotency_key: key.clone(),
        accounting: LeaseAccounting::Tenant,
        cleanup_reason: None,
        cleanup_started_at: None,
        sandbox_lost: false,
        pending_dispatch: None,
    });
    Ok(record)
}

#[tokio::test]
async fn ordinary_delete_observes_provider_cleanup_deadlines() -> TestResult {
    let bus = Arc::new(CapturingBus::new(mock_provider_response()?));
    let core = make_core_with_bus(bus.clone())?;
    let tenant = TenantId::new("delete-deadline")?;
    for (provider, label, seconds) in [
        (ProviderKind::Celesto, "celesto", 100),
        (ProviderKind::Virtax, "virtax", 100),
        (ProviderKind::Fly, "fly", 30),
    ] {
        let lease_id = LeaseId::new(label);
        let key = LeaseRequestKey::new(label)?;
        let mut running = managed_workspace_record(&tenant, &lease_id, &key)?;
        running.provider = provider;
        running.spec = with_spec_parts(running.spec, |parts| parts.workspace = WorkspaceSource::empty())?;
        let mut pending = running.clone();
        pending.status = LeaseStatus::Pending;
        pending.sandbox_id.clear();
        assert!(core.idempotency.begin_attempt(&tenant, &key, &pending).await?);
        assert!(
            core.idempotency
                .replace_attempt(&tenant, &key, &pending, &running)
                .await?
        );
        core.active_leases.put(&running).await?;

        let response = core
            .handle_delete_lease(DeleteLeaseRequest {
                tenant: tenant.clone(),
                lease_id,
                operation_id: None,
            })
            .await;
        assert!(matches!(response, DeleteLeaseResponse::Deleted { .. }), "{response:?}");
        assert_eq!(*locked(&bus.last_request_timeout)?, Some(Duration::from_secs(seconds)));
    }
    Ok(())
}

#[tokio::test]
async fn managed_workspace_delete_replays_durable_teardown_after_broker_restart() -> TestResult {
    let server = crate::test_support::LocalNats::start().await;
    let jetstream = async_nats::jetstream::new(server.client.clone());
    let bucket = "workspace-teardown";
    let mut core = make_core_with_bus(Arc::new(CapturingBus::new(mock_provider_response()?)))?;
    core.idempotency = Arc::new(crate::idempotency::NatsKvIdempotencyStore::new(jetstream.clone(), bucket).await?);
    let tenant = TenantId::new("workspace-tenant")?;
    let mut released_leases = Vec::new();

    for expire in [false, true] {
        let label = if expire { "expired" } else { "deleted" };
        let lease_id = LeaseId::new(label);
        let key = LeaseRequestKey::new(label)?;
        let mut running = managed_workspace_record(&tenant, &lease_id, &key)?;
        if expire {
            running.deadline = SystemTime::UNIX_EPOCH;
        }
        let mut pending = running.clone();
        pending.status = LeaseStatus::Pending;
        pending.sandbox_id.clear();
        if !expire {
            let unstarted_key = LeaseRequestKey::new("never-started")?;
            let mut unstarted = pending.clone();
            unstarted
                .dispatch_attempt
                .as_mut()
                .ok_or("missing attempt")?
                .idempotency_key = unstarted_key.clone();
            assert!(
                core.idempotency
                    .begin_attempt(&tenant, &unstarted_key, &unstarted)
                    .await?
            );
            let abandoned = LeaseRecord {
                status: LeaseStatus::Released,
                ..unstarted.clone()
            };
            assert!(
                core.idempotency
                    .replace_attempt(&tenant, &unstarted_key, &unstarted, &abandoned)
                    .await?
            );
        }
        assert!(core.idempotency.begin_attempt(&tenant, &key, &pending).await?);
        assert!(
            core.idempotency
                .replace_attempt(&tenant, &key, &pending, &running)
                .await?
        );
        core.active_leases.put(&running).await?;
        if !expire {
            let mut different = make_host_mount_request(vec![ProviderKind::DarwinVm], "/srv/workspaces/other-slot")?;
            different.tenant = tenant.clone();
            different.idempotency_key = key.clone();
            assert!(matches!(
                core.handle_lease_request(different).await,
                LeaseResponse::Denied(LeaseError::InvalidSpec { .. })
            ));
            let mut matched = make_host_mount_request(vec![ProviderKind::DarwinVm], WORKSPACE_SLOT)?;
            matched.tenant = tenant.clone();
            matched.idempotency_key = key.clone();
            assert!(
                matches!(core.handle_lease_request(matched).await, LeaseResponse::Granted(grant) if grant.lease_id == lease_id)
            );
            let source = LeaseId::new("unrelated-fork-source");
            core.active_leases
                .put(&running_source_record(&tenant, &source)?)
                .await?;
            assert!(matches!(
                core.handle_fork_request(trogon_sandbox_contract::LeaseForkRequest {
                    tenant: tenant.clone(),
                    source_lease_id: source,
                    ttl_seconds: 60,
                    idempotency_key: key.as_str().to_owned(),
                })
                .await,
                LeaseResponse::Denied(LeaseError::InvalidSpec { .. })
            ));
        }
        let request = DeleteLeaseRequest {
            tenant: tenant.clone(),
            lease_id,
            operation_id: None,
        };
        if expire {
            core.reconcile_expired_leases().await;
        } else {
            assert_eq!(
                core.handle_delete_workspace_lease(request.clone(), &key).await,
                DeleteLeaseResponse::Deleted { operation_id: None }
            );
        }
        let released = core
            .idempotency
            .get_attempt(&tenant, &key)
            .await?
            .ok_or("missing released attempt")?;
        assert_eq!(released.status, LeaseStatus::Released);
        assert_eq!(
            released
                .dispatch_attempt
                .as_ref()
                .and_then(|attempt| attempt.cleanup_reason),
            Some(if expire {
                LeaseReleasedReason::Expired
            } else {
                LeaseReleasedReason::Cancelled
            }),
        );
        released_leases.push((request, key, released));
    }

    let mut restarted = fresh_core(Arc::new(MockBus {
        provider_response: Bytes::new(),
    }))?;
    restarted.idempotency = Arc::new(crate::idempotency::NatsKvIdempotencyStore::new(jetstream, bucket).await?);
    for (request, key, mut released) in released_leases {
        let reservation = DeleteWorkspaceReservationRequest {
            tenant: request.tenant.clone(),
            creation_key: key.clone(),
            workspace_path: WORKSPACE_SLOT.into(),
        };
        assert_eq!(
            restarted.handle_delete_lease(request.clone()).await,
            DeleteLeaseResponse::Denied(LeaseError::LeaseNotFound {
                lease_id: request.lease_id.clone()
            }),
        );
        for (invalid, invalid_key) in [
            (request.clone(), LeaseRequestKey::new("unknown")?),
            (request.clone(), LeaseRequestKey::new("never-started")?),
            (
                DeleteLeaseRequest {
                    tenant: TenantId::new("foreign-tenant")?,
                    ..request.clone()
                },
                key.clone(),
            ),
            (
                DeleteLeaseRequest {
                    lease_id: LeaseId::new("wrong-lease"),
                    ..request.clone()
                },
                key.clone(),
            ),
        ] {
            assert!(matches!(
                restarted.handle_delete_workspace_lease(invalid, &invalid_key).await,
                DeleteLeaseResponse::Denied(LeaseError::LeaseNotFound { .. })
            ));
        }
        assert_eq!(
            restarted.handle_delete_workspace_lease(request.clone(), &key).await,
            DeleteLeaseResponse::Deleted { operation_id: None },
        );
        assert_eq!(
            restarted
                .handle_delete_workspace_reservation(reservation.clone())
                .await
                .confirmed_lease_id,
            Some(request.lease_id.clone())
        );
        restarted.active_leases.put(&released).await?;
        assert_eq!(
            restarted.handle_delete_workspace_lease(request.clone(), &key).await,
            DeleteLeaseResponse::Deleted { operation_id: None },
        );
        released.worker_id = Some(WorkerId::new("different-worker")?);
        released.status = LeaseStatus::Running;
        restarted.active_leases.put(&released).await?;
        assert!(matches!(
            restarted.handle_delete_workspace_lease(request, &key).await,
            DeleteLeaseResponse::Denied(LeaseError::LeaseNotFound { .. })
        ));
        assert!(
            restarted
                .handle_delete_workspace_reservation(reservation)
                .await
                .confirmed_lease_id
                .is_none()
        );
    }
    Ok(())
}

#[tokio::test]
async fn reservation_only_delete_requires_teardown_when_the_create_was_unacknowledged() -> TestResult {
    let server = crate::test_support::LocalNats::start().await;
    let jetstream = async_nats::jetstream::new(server.client.clone());
    let bucket = "unacknowledged-workspace";
    let mut core = make_core(Bytes::new())?;
    core.idempotency = Arc::new(crate::idempotency::NatsKvIdempotencyStore::new(jetstream.clone(), bucket).await?);
    let reservation = DeleteWorkspaceReservationRequest {
        tenant: TenantId::new("workspace-tenant")?,
        creation_key: LeaseRequestKey::new("unacknowledged-create")?,
        workspace_path: WORKSPACE_SLOT.into(),
    };
    let id = LeaseId::new("unacknowledged-lease");
    assert!(
        core.handle_delete_workspace_reservation(reservation.clone())
            .await
            .confirmed_lease_id
            .is_none()
    );
    let mut pending = managed_workspace_record(&reservation.tenant, &id, &reservation.creation_key)?;
    pending.status = LeaseStatus::Pending;
    pending.sandbox_id.clear();
    assert!(
        core.idempotency
            .begin_attempt(&reservation.tenant, &reservation.creation_key, &pending)
            .await?
    );
    for invalid in [
        DeleteWorkspaceReservationRequest {
            tenant: TenantId::new("other-tenant")?,
            ..reservation.clone()
        },
        DeleteWorkspaceReservationRequest {
            workspace_path: "/srv/workspaces/other-slot".into(),
            ..reservation.clone()
        },
        DeleteWorkspaceReservationRequest {
            creation_key: LeaseRequestKey::new("other-key")?,
            ..reservation.clone()
        },
    ] {
        assert!(
            core.handle_delete_workspace_reservation(invalid)
                .await
                .confirmed_lease_id
                .is_none()
        );
    }
    assert!(
        core.handle_delete_workspace_reservation(reservation.clone())
            .await
            .confirmed_lease_id
            .is_none()
    );
    let cancelling = core
        .idempotency
        .get_attempt(&reservation.tenant, &reservation.creation_key)
        .await?
        .ok_or("missing attempt")?;
    assert_eq!(cancelling.status, LeaseStatus::Cancelling);

    let signer = Arc::new(trogon_sandbox_protocol::DispatchSigner::new(
        "workspace-cleanup",
        [19; 32],
    ));
    let worker = Arc::new(SignedWorkspaceCleanup {
        tenant: reservation.tenant.clone(),
        verifier: trogon_sandbox_protocol::DispatchVerifier::new(trogon_sandbox_protocol::EnforcementMode::Require)
            .with_key("workspace-cleanup", &signer.public_key_b64())?,
        receipt: Mutex::new(None),
    });
    let mut restarted = make_core(Bytes::new())?;
    restarted.bus = Arc::new(crate::signing_bus::SigningBus::new(
        worker.clone(),
        restarted.active_leases.clone(),
        signer,
    ));
    restarted.idempotency = Arc::new(crate::idempotency::NatsKvIdempotencyStore::new(jetstream, bucket).await?);
    let deleted = restarted.handle_delete_workspace_reservation(reservation.clone()).await;
    assert_eq!(deleted.confirmed_lease_id.as_ref(), Some(&id));
    let cleanup = locked(&worker.receipt)?.clone().ok_or("missing cleanup dispatch")?;
    assert_eq!(cleanup.identity.lease_id, id);
    assert_eq!(
        cleanup.identity.target.attempt_id,
        pending.dispatch_attempt.ok_or("missing attempt")?.id
    );
    restarted.active_leases.delete(&id).await?;
    restarted.bus = Arc::new(MockBus {
        provider_response: Bytes::new(),
    });
    assert_eq!(
        restarted.handle_delete_workspace_reservation(reservation).await,
        deleted
    );
    Ok(())
}

#[tokio::test]
async fn native_ambiguous_dispatch_timeout_keeps_an_actionable_pending_lease() -> TestResult {
    assert_native_dispatch_remains_recoverable(None).await?;
    Ok(())
}

#[tokio::test]
async fn native_ambiguous_dispatch_reply_keeps_an_actionable_pending_lease() -> TestResult {
    assert_native_dispatch_remains_recoverable(Some(Bytes::from_static(b"not a lease receipt"))).await?;
    Ok(())
}

#[tokio::test]
async fn native_dispatch_receipt_without_exact_target_identity_stays_pending() -> TestResult {
    assert_native_dispatch_remains_recoverable(Some(mock_provider_response()?)).await?;
    Ok(())
}

#[tokio::test]
async fn targeted_worker_denials_keep_claims_until_exact_cleanup_then_preserve_failed_reason() -> TestResult {
    for denial in [
        ProviderDispatchReply::LaunchFailed {
            provider_error: "image unavailable".into(),
        },
        ProviderDispatchReply::DispatchRejected {
            decode_error: "invalid dispatch".into(),
        },
    ] {
        let expected = match &denial {
            ProviderDispatchReply::LaunchFailed { provider_error } => LeaseError::ProviderLaunchFailed {
                provider: ProviderKind::Fly,
                reason: provider_error.clone(),
            },
            ProviderDispatchReply::DispatchRejected { decode_error } => LeaseError::ProviderRejectedDispatch {
                provider: ProviderKind::Fly,
                reason: decode_error.clone(),
            },
            _ => return Err("unexpected denial variant".into()),
        };
        let (core, bus, drive, request) = native_failure_fixture(Some(serde_json::to_vec(&denial)?.into())).await?;
        let response = core.handle_lease_request(request.clone()).await;
        assert_eq!(response, LeaseResponse::Denied(expected));
        let record = core.active_leases.all().await?.pop().ok_or("no lease record")?;
        assert_eq!(record.status, LeaseStatus::Cancelling);
        assert_eq!(
            core.drive_store
                .get(&drive)
                .await?
                .ok_or("record missing")?
                .attached_lease,
            Some(record.lease_id.clone())
        );
        assert_eq!(core.quota.active_lease_count(&request.tenant).await?, 1);
        assert!(
            core.handle_cancel(record.lease_id.clone(), LeaseReleasedReason::Failed)
                .await
                .is_err()
        );
        assert_eq!(
            core.drive_store
                .get(&drive)
                .await?
                .ok_or("record missing")?
                .attached_lease,
            Some(record.lease_id.clone())
        );
        assert_eq!(core.quota.active_lease_count(&request.tenant).await?, 1);
        bus.cleanup_mode.store(1, Ordering::SeqCst);
        core.handle_cancel(record.lease_id.clone(), LeaseReleasedReason::Failed)
            .await?;
        assert!(
            core.drive_store
                .get(&drive)
                .await?
                .ok_or("record missing")?
                .attached_lease
                .is_none()
        );
        assert_eq!(core.quota.active_lease_count(&request.tenant).await?, 0);
        assert_eq!(
            bus.last_release
                .lock()
                .map_err(|_| "poisoned lock")?
                .as_ref()
                .ok_or("missing value")?
                .reason,
            LeaseReleasedReason::Failed
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_worker_that_could_not_act_leaves_the_attempt_pending_with_its_claims() -> TestResult {
    // A redrive whose payload the worker could not receive must not tear down an attempt that may
    // already be running: the broker keeps it pending and sends it again.
    let unavailable = ProviderDispatchReply::Unavailable {
        unavailable: "payload transfer failed".into(),
    };
    let (core, bus, drive, request) = native_failure_fixture(Some(serde_json::to_vec(&unavailable)?.into())).await?;
    bus.cleanup_mode.store(1, Ordering::SeqCst);
    let response = core.handle_lease_request(request.clone()).await;
    assert!(
        matches!(response, LeaseResponse::Denied(LeaseError::Backend { .. })),
        "{response:?}"
    );
    let record = core.active_leases.all().await?.pop().ok_or("no lease record")?;
    assert_eq!(record.status, LeaseStatus::Pending, "no cleanup was started");
    assert_eq!(
        core.drive_store
            .get(&drive)
            .await?
            .ok_or("record missing")?
            .attached_lease,
        Some(record.lease_id.clone())
    );
    assert_eq!(core.quota.active_lease_count(&request.tenant).await?, 1);
    Ok(())
}

#[tokio::test]
async fn targeted_worker_denial_releases_its_claims_once_the_worker_confirms_cleanup() -> TestResult {
    let denial = ProviderDispatchReply::LaunchFailed {
        provider_error: "insufficient free disk space".into(),
    };
    let (core, bus, drive, request) = native_failure_fixture(Some(serde_json::to_vec(&denial)?.into())).await?;
    bus.cleanup_mode.store(1, Ordering::SeqCst);
    let response = core.handle_lease_request(request.clone()).await;
    assert!(
        matches!(response, LeaseResponse::Denied(LeaseError::ProviderLaunchFailed { .. })),
        "{response:?}"
    );
    let record = core.active_leases.all().await?.pop().ok_or("no lease record")?;
    assert_eq!(record.status, LeaseStatus::Released);
    assert!(
        core.drive_store
            .get(&drive)
            .await?
            .ok_or("record missing")?
            .attached_lease
            .is_none()
    );
    assert_eq!(core.quota.active_lease_count(&request.tenant).await?, 0);
    assert_eq!(
        bus.last_release
            .lock()
            .map_err(|_| "poisoned lock")?
            .as_ref()
            .ok_or("missing value")?
            .reason,
        LeaseReleasedReason::Failed
    );
    Ok(())
}

#[tokio::test]
async fn targeted_release_retries_keep_the_first_durable_release_time() -> TestResult {
    let (core, bus, _, request) = native_failure_fixture(None).await?;
    assert!(matches!(
        core.handle_lease_request(request).await,
        LeaseResponse::Denied(_)
    ));
    let original = core.active_leases.all().await?.pop().ok_or("no lease record")?;
    let before = SystemTime::now();
    assert!(
        core.handle_cancel(original.lease_id.clone(), LeaseReleasedReason::Completed)
            .await
            .is_err()
    );
    let journal = core
        .idempotency
        .get_attempt(
            &original.tenant,
            &original
                .dispatch_attempt
                .as_ref()
                .ok_or("missing value")?
                .idempotency_key,
        )
        .await?
        .ok_or("record missing")?;
    let journal = serde_json::to_value(journal)?;
    let first_time = journal["dispatch_attempt"]["cleanup_started_at"].clone();
    let stamped: SystemTime = serde_json::from_value(first_time.clone()).map_err(|error| {
        format!("cleanup must durably stamp its first release time before requesting teardown: {error}")
    })?;
    assert!(stamped >= before && stamped <= SystemTime::now());

    core.active_leases.put(&original).await?;
    bus.cleanup_mode.store(1, Ordering::SeqCst);
    core.reconcile_expired_leases().await;
    let published = serde_json::to_value(
        bus.last_release
            .lock()
            .map_err(|_| "poisoned lock")?
            .as_ref()
            .ok_or("missing value")?,
    )?;
    assert_eq!(published["released_at"], first_time);
    Ok(())
}

#[tokio::test]
async fn targeted_cleanup_preserves_the_first_reason_after_concurrent_retries() -> TestResult {
    for first_reason in [LeaseReleasedReason::Failed, LeaseReleasedReason::Cancelled] {
        let (core, bus, drive, request) = native_failure_fixture(None).await?;
        assert!(matches!(
            core.handle_lease_request(request.clone()).await,
            LeaseResponse::Denied(_)
        ));
        let record = core.active_leases.all().await?.pop().ok_or("no lease record")?;
        assert!(core.handle_cancel(record.lease_id.clone(), first_reason).await.is_err());
        let (cancel, failed) = tokio::join!(
            core.handle_cancel(record.lease_id.clone(), LeaseReleasedReason::Cancelled),
            core.handle_cancel(record.lease_id.clone(), LeaseReleasedReason::Failed),
        );
        assert!(cancel.is_err());
        assert!(failed.is_err());
        assert_eq!(core.quota.active_lease_count(&request.tenant).await?, 1);
        assert_eq!(
            core.drive_store
                .get(&drive)
                .await?
                .ok_or("record missing")?
                .attached_lease,
            Some(record.lease_id.clone())
        );
        bus.cleanup_mode.store(1, Ordering::SeqCst);
        core.reconcile_expired_leases().await;
        assert_eq!(
            bus.last_release
                .lock()
                .map_err(|_| "poisoned lock")?
                .as_ref()
                .ok_or("missing value")?
                .reason,
            first_reason
        );
        assert_eq!(core.quota.active_lease_count(&request.tenant).await?, 0);
        assert!(
            core.drive_store
                .get(&drive)
                .await?
                .ok_or("record missing")?
                .attached_lease
                .is_none()
        );
    }
    Ok(())
}

#[tokio::test]
async fn cleanup_reason_journal_recovers_when_the_active_index_did_not_commit() -> TestResult {
    let (core, bus, drive, request) = native_failure_fixture(None).await?;
    assert!(matches!(
        core.handle_lease_request(request.clone()).await,
        LeaseResponse::Denied(_)
    ));
    let stale = core.active_leases.all().await?.pop().ok_or("no lease record")?;
    assert!(
        core.handle_cancel(stale.lease_id.clone(), LeaseReleasedReason::Failed)
            .await
            .is_err()
    );
    core.active_leases.put(&stale).await?;
    bus.cleanup_mode.store(1, Ordering::SeqCst);
    core.reconcile_expired_leases().await;
    assert_eq!(core.quota.active_lease_count(&request.tenant).await?, 0);
    assert!(
        core.drive_store
            .get(&drive)
            .await?
            .ok_or("record missing")?
            .attached_lease
            .is_none()
    );
    assert_eq!(
        bus.last_release
            .lock()
            .map_err(|_| "poisoned lock")?
            .as_ref()
            .ok_or("missing value")?
            .reason,
        LeaseReleasedReason::Failed
    );
    Ok(())
}

#[tokio::test]
async fn a_late_provider_grant_cannot_revive_a_cancelled_dispatch_attempt() -> TestResult {
    let mut core = make_core(mock_provider_response()?)?;
    let bus = Arc::new(GatedReceiptBus {
        entered: Default::default(),
        resume: Default::default(),
    });
    core.bus = bus.clone();
    let core = Arc::new(core);
    let request = make_request(vec![ProviderKind::Fly])?;
    let allocating = tokio::spawn({
        let core = core.clone();
        async move { core.handle_lease_request(request).await }
    });
    tokio::time::timeout(Duration::from_secs(2), bus.entered.notified()).await?;
    let record = core.active_leases.all().await?.pop().ok_or("no lease record")?;
    assert!(
        record
            .dispatch_attempt
            .as_ref()
            .is_some_and(|attempt| attempt.pending_dispatch.is_some()),
        "the in-flight dispatch is journaled before the cancel"
    );
    core.handle_cancel(record.lease_id.clone(), LeaseReleasedReason::Cancelled)
        .await?;
    let cancelled = core
        .active_leases
        .get(&record.lease_id)
        .await?
        .ok_or("record missing")?;
    assert!(
        cancelled
            .dispatch_attempt
            .as_ref()
            .is_some_and(|attempt| attempt.pending_dispatch.is_none()),
        "a cancelled attempt drops its journaled dispatch"
    );
    bus.resume.notify_one();
    let response = tokio::time::timeout(Duration::from_secs(2), allocating).await??;
    assert!(matches!(response, LeaseResponse::Denied(_)), "{response:?}");
    assert_eq!(
        core.active_leases
            .get(&record.lease_id)
            .await?
            .ok_or("record missing")?
            .status,
        LeaseStatus::Released
    );
    assert_eq!(core.quota.active_lease_count(&record.tenant).await?, 0);
    Ok(())
}

#[tokio::test]
async fn targeted_cleanup_requires_receipt_and_preserves_exact_attempt_accounting() -> TestResult {
    let (core, bus, drive, request) = native_failure_fixture(None).await?;
    let _ = core.handle_lease_request(request.clone()).await;
    let record = core.active_leases.all().await?.pop().ok_or("no lease record")?;
    assert!(
        core.handle_cancel(record.lease_id.clone(), LeaseReleasedReason::Cancelled)
            .await
            .is_err()
    );
    assert_eq!(core.quota.active_lease_count(&request.tenant).await?, 1);
    assert_eq!(
        core.drive_store
            .get(&drive)
            .await?
            .ok_or("record missing")?
            .attached_lease,
        Some(record.lease_id.clone())
    );
    bus.cleanup_mode.store(1, Ordering::SeqCst);
    core.handle_cancel(record.lease_id.clone(), LeaseReleasedReason::Cancelled)
        .await?;
    core.handle_cancel(record.lease_id.clone(), LeaseReleasedReason::Cancelled)
        .await?;
    assert_eq!(core.quota.active_lease_count(&request.tenant).await?, 0);
    assert!(
        core.drive_store
            .get(&drive)
            .await?
            .ok_or("record missing")?
            .attached_lease
            .is_none()
    );
    assert_eq!(
        core.active_leases
            .get(&record.lease_id)
            .await?
            .ok_or("record missing")?
            .status,
        LeaseStatus::Released
    );
    assert!(matches!(
        core.handle_lease_request(request).await,
        LeaseResponse::Denied(_)
    ));
    assert_eq!(bus.dispatches.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn failed_release_notification_remains_reconcilable_without_double_refund() -> TestResult {
    let (core, bus, _, request) = native_failure_fixture(None).await?;
    let tenant = request.tenant.clone();
    let _ = core.handle_lease_request(request).await;
    let record = core.active_leases.all().await?.pop().ok_or("no lease record")?;
    bus.cleanup_mode.store(1, Ordering::SeqCst);
    bus.fail_release_publish.store(true, Ordering::SeqCst);
    assert!(
        core.handle_cancel(record.lease_id.clone(), LeaseReleasedReason::Cancelled)
            .await
            .is_err()
    );
    assert_eq!(
        core.active_leases
            .get(&record.lease_id)
            .await?
            .ok_or("record missing")?
            .status,
        LeaseStatus::Cancelling
    );
    assert_eq!(core.quota.active_lease_count(&tenant).await?, 0);
    bus.fail_release_publish.store(false, Ordering::SeqCst);
    core.reconcile_expired_leases().await;
    assert_eq!(
        core.active_leases
            .get(&record.lease_id)
            .await?
            .ok_or("record missing")?
            .status,
        LeaseStatus::Released
    );
    assert_eq!(bus.released_events.load(Ordering::SeqCst), 1);
    assert_eq!(core.quota.active_lease_count(&tenant).await?, 0);
    Ok(())
}

#[tokio::test]
async fn targeted_quota_refusal_preserves_the_public_error_without_dispatching() -> TestResult {
    let (mut core, bus, drive, request) = native_failure_fixture(None).await?;
    core.config.default_cpu_cap = 1;
    let response = core.handle_lease_request(request.clone()).await;
    assert!(
        matches!(response, LeaseResponse::Denied(LeaseError::QuotaExceeded { .. })),
        "{response:?}"
    );
    assert_eq!(bus.dispatches.load(Ordering::SeqCst), 0);
    assert!(
        core.drive_store
            .get(&drive)
            .await?
            .ok_or("record missing")?
            .attached_lease
            .is_none()
    );
    assert_eq!(core.quota.active_lease_count(&request.tenant).await?, 0);
    Ok(())
}

#[tokio::test]
async fn purge_cannot_accept_a_release_only_cleanup_receipt() -> TestResult {
    let (core, bus, drive, request) = native_failure_fixture(None).await?;
    let _ = core.handle_lease_request(request.clone()).await;
    let record = core.active_leases.all().await?.pop().ok_or("no lease record")?;
    bus.cleanup_mode.store(2, Ordering::SeqCst);
    assert!(
        core.cancel_lease(record.lease_id.clone(), CancelIntent::Purge)
            .await
            .is_err()
    );
    assert_eq!(core.quota.active_lease_count(&request.tenant).await?, 1);
    assert_eq!(
        core.drive_store
            .get(&drive)
            .await?
            .ok_or("record missing")?
            .attached_lease,
        Some(record.lease_id)
    );
    Ok(())
}
