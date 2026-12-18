use super::*;
use trogon_sandbox_contract::{CapabilityNeed, CapabilityRequirements, GuestExecutionMode, GuestRuntime};

async fn fixture(
    admitted: Option<bool>,
    mode: GuestExecutionMode,
    heartbeat_cpu_limit: bool,
) -> Result<(BrokerCore, LeaseRequest, LeaseRecord), Box<dyn Error>> {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    let mut request = make_request(vec![ProviderKind::DarwinVm])?;
    request.name = Some(LeaseName::new("cpu-admission")?);
    let guest = serde_json::from_value(serde_json::json!({
        "os": "darwin", "architecture": "arm64", "execution_mode": mode,
    }))?;
    request = edit_request_spec(request, |parts| parts.platform.guest = Some(guest))?;
    let mut profile = default_capability_profile();
    profile.provider = ProviderKind::DarwinVm;
    profile.resources.enforces_cpu_time_limit = heartbeat_cpu_limit.into();
    profile.placement.guest = Some(GuestRuntime {
        os: guest.os,
        architecture: guest.architecture,
        execution_mode: mode,
        accelerator: None,
    });
    let mut heartbeat = worker_heartbeat("cpu-owner", ProviderKind::DarwinVm, profile)?;
    heartbeat.dispatch_protocol = trogon_sandbox_contract::WorkerDispatchProtocol::TargetedV1;
    heartbeat.supports_lease_epoch = CapabilitySupport::Supported;
    registry.inject(heartbeat).await;
    let core = make_core_with_registry(mock_provider_response()?, registry, false)?;
    let mut record = running_source_record(&request.tenant, &LeaseId::new("cpu-admitted"))?;
    record.provider = ProviderKind::DarwinVm;
    record.worker_id = Some(WorkerId::new("cpu-owner")?);
    record.spec = with_spec_parts(record.spec, |parts| parts.platform.guest = Some(guest))?;
    let mut attempt = serde_json::json!({
        "id": "cpu-attempt", "epoch": 1, "idempotency_key": request.idempotency_key,
        "accounting": "tenant",
    });
    if let Some(admitted) = admitted {
        attempt["required_cpu_time_limit"] = admitted.into();
    }
    record.epoch = Some(serde_json::from_value(serde_json::json!(1))?);
    record.dispatch_attempt = Some(serde_json::from_value(attempt)?);
    core.active_leases.put(&record).await?;
    let mut pending = record.clone();
    pending.status = LeaseStatus::Pending;
    core.idempotency
        .begin_attempt(&record.tenant, &request.idempotency_key, &pending)
        .await?;
    core.idempotency
        .replace_attempt(&record.tenant, &request.idempotency_key, &pending, &record)
        .await?;
    core.named_leases
        .set(&record.tenant, "cpu-admission", &record.lease_id)
        .await?;
    Ok((core, request, record))
}

fn strict(request: &mut LeaseRequest) {
    request.required_capabilities = Some(CapabilityRequirements {
        needs_cpu_time_limit: CapabilityNeed::Required,
        ..Default::default()
    });
}

#[tokio::test]
async fn admitted_named_and_idempotent_wasm_retry_retains_cpu_admission() -> TestResult {
    for heartbeat_cpu_limit in [false, true] {
        let (core, mut request, record) = fixture(Some(true), GuestExecutionMode::Wasm, heartbeat_cpu_limit).await?;
        strict(&mut request);
        for key in [request.idempotency_key.clone(), LeaseRequestKey::new("named-retry")?] {
            request.idempotency_key = key;
            let response = core.handle_lease_request(request.clone()).await;
            assert!(
                matches!(response, LeaseResponse::Granted(ref grant)
                if grant.lease_id == record.lease_id && grant.capabilities.iter().any(|value| value == "cpu_time_limit")),
                "genuinely admitted retry must use its durable admission, got {response:?}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn legacy_and_soft_records_cannot_gain_cpu_admission_from_a_new_heartbeat() -> TestResult {
    for admitted in [None, Some(false)] {
        let (core, mut request, _) = fixture(admitted, GuestExecutionMode::Wasm, true).await?;
        let ordinary = core.handle_lease_request(request.clone()).await;
        assert!(
            matches!(ordinary, LeaseResponse::Granted(ref grant)
            if !grant.capabilities.iter().any(|value| value == "cpu_time_limit")),
            "a newer heartbeat must not upgrade the existing lease, got {ordinary:?}"
        );
        strict(&mut request);
        for key in [request.idempotency_key.clone(), LeaseRequestKey::new("stricter-retry")?] {
            request.idempotency_key = key;
            assert!(matches!(
                core.handle_lease_request(request.clone()).await,
                LeaseResponse::Denied(LeaseError::NoWorkerSatisfiesCapabilities { .. })
            ));
        }
    }
    Ok(())
}

#[tokio::test]
async fn cpu_admission_is_frozen_in_attempt_replacement_identity() -> TestResult {
    let (core, request, record) = fixture(Some(true), GuestExecutionMode::Wasm, true).await?;
    let mut changed = serde_json::to_value(&record)?;
    changed["dispatch_attempt"]["required_cpu_time_limit"] = false.into();
    let changed = serde_json::from_value(changed)?;
    assert!(
        core.idempotency
            .replace_attempt(&record.tenant, &request.idempotency_key, &record, &changed)
            .await
            .is_err(),
        "attempt replacement must reject changes to durable CPU admission"
    );
    Ok(())
}

#[tokio::test]
async fn stopped_or_withdrawn_projection_is_not_revived_by_a_strict_retry() -> TestResult {
    for withdrawn in [false, true] {
        let (core, mut request, record) = fixture(Some(true), GuestExecutionMode::Wasm, true).await?;
        strict(&mut request);
        if withdrawn {
            core.active_leases.delete(&record.lease_id).await?;
        } else {
            let mut stopped = record.clone();
            stopped.status = LeaseStatus::Released;
            core.active_leases.put(&stopped).await?;
        }
        let response = core.handle_lease_request(request).await;
        if withdrawn {
            assert!(matches!(response, LeaseResponse::Denied(_)), "{response:?}");
        } else {
            assert_eq!(
                response,
                LeaseResponse::Denied(LeaseError::IdempotencyKeyLeaseEnded {
                    lease_id: record.lease_id.clone()
                })
            );
        }
        let current = core.active_leases.get(&record.lease_id).await?;
        if withdrawn {
            assert!(current.is_none(), "strict retry must not recreate a withdrawn lease");
        } else {
            assert_eq!(current.ok_or("stopped record missing")?.status, LeaseStatus::Released);
        }
    }
    Ok(())
}

/// #2899: a strict retry of a cancelled lease learns its key is spent, not
/// that no worker fits.
#[tokio::test]
async fn strict_retry_of_a_released_journal_reports_the_key_spent() -> TestResult {
    let (core, mut request, record) = fixture(Some(true), GuestExecutionMode::Wasm, true).await?;
    strict(&mut request);
    let mut released = record.clone();
    released.status = LeaseStatus::Released;
    assert!(
        core.idempotency
            .replace_attempt(&record.tenant, &request.idempotency_key, &record, &released)
            .await?
    );
    core.active_leases.delete(&record.lease_id).await?;

    assert_eq!(
        core.handle_lease_request(request).await,
        LeaseResponse::Denied(LeaseError::IdempotencyKeyLeaseEnded {
            lease_id: record.lease_id.clone()
        })
    );
    assert!(core.active_leases.get(&record.lease_id).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn native_legacy_lease_is_not_upgraded_to_a_cpu_time_claim() -> TestResult {
    let (core, mut request, _) = fixture(None, GuestExecutionMode::Native, true).await?;
    strict(&mut request);
    assert!(matches!(
        core.handle_lease_request(request).await,
        LeaseResponse::Denied(LeaseError::NoWorkerSatisfiesCapabilities { .. })
    ));
    Ok(())
}

#[tokio::test]
async fn strict_retry_never_overwrites_current_owner_or_expired_state() -> TestResult {
    for change in ["tenant", "worker", "sandbox", "expired", "terminal"] {
        let (core, mut request, record) = fixture(Some(true), GuestExecutionMode::Wasm, true).await?;
        strict(&mut request);
        let mut current = record.clone();
        match change {
            "tenant" => current.tenant = TenantId::new("another-owner")?,
            "worker" => current.worker_id = Some(WorkerId::new("replacement-worker")?),
            "sandbox" => current.sandbox_id = "replacement-sandbox".into(),
            "expired" => current.deadline = SystemTime::UNIX_EPOCH,
            "terminal" => {
                current
                    .dispatch_attempt
                    .as_mut()
                    .ok_or("attempt missing")?
                    .cleanup_reason = Some(LeaseReleasedReason::Failed)
            }
            _ => unreachable!(),
        }
        core.active_leases.put(&current).await?;
        let response = core.handle_lease_request(request).await;
        if matches!(change, "expired" | "terminal") {
            assert_eq!(
                response,
                LeaseResponse::Denied(LeaseError::IdempotencyKeyLeaseEnded {
                    lease_id: record.lease_id.clone()
                }),
                "{change}"
            );
        } else {
            assert!(matches!(response, LeaseResponse::Denied(_)), "{change}");
        }
        assert_eq!(
            core.active_leases.get(&record.lease_id).await?,
            Some(current),
            "{change}"
        );
    }
    Ok(())
}

struct AdmissionBus;

#[async_trait::async_trait]
impl crate::bus::BrokerBus for AdmissionBus {
    async fn request(&self, _subject: &str, payload: Bytes) -> anyhow::Result<Bytes> {
        if let Ok(cleanup) = serde_json::from_slice::<trogon_sandbox_contract::ProviderCleanupRequest>(&payload) {
            return Ok(
                serde_json::to_vec(&trogon_sandbox_contract::ProviderCleanupResponse::Cleaned {
                    identity: cleanup.identity,
                    intent: cleanup.intent,
                })?
                .into(),
            );
        }
        let dispatch: trogon_sandbox_contract::ProviderDispatchPayload = serde_json::from_slice(&payload)?;
        let target = dispatch
            .target
            .ok_or_else(|| anyhow::anyhow!("targeted dispatch missing its owner"))?;
        Ok(serde_json::to_vec(&CoreProviderLease {
            sandbox_id: SandboxId::new("admitted-sandbox")?,
            evidence_subject: "admitted-evidence".into(),
            epoch: target.epoch,
            worker_id: Some(target.worker_id),
            attempt_id: Some(target.attempt_id),
        })?
        .into())
    }

    async fn publish(&self, _subject: &str, _payload: Bytes) -> anyhow::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn actual_targeted_dispatch_persists_its_original_cpu_requirement() -> TestResult {
    for required in [false, true] {
        let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
        let mut request = make_request(vec![ProviderKind::DarwinVm])?;
        let guest = serde_json::from_value(serde_json::json!({
            "os":"darwin", "architecture":"arm64", "execution_mode":"wasm",
        }))?;
        let image: OciImageRef = serde_json::from_value(serde_json::json!({
            "registry":"images.example.test", "repository":"guest", "digest":format!("sha256:{}", "ab".repeat(32)),
        }))?;
        request = edit_request_spec(request, |parts| {
            parts.platform.guest = Some(guest);
            parts.image = SandboxImage::Registry {
                reference: image.clone(),
                pull_secret: None,
            };
        })?;
        if required {
            strict(&mut request);
        }
        let mut profile = default_capability_profile();
        profile.provider = ProviderKind::DarwinVm;
        profile.resources.enforces_cpu_time_limit = CapabilitySupport::Supported;
        profile.isolation.default_tier = trogon_sandbox_contract::IsolationTier::WasmMicroVm;
        profile.isolation.supported_tiers = vec![trogon_sandbox_contract::IsolationTier::WasmMicroVm];
        profile.placement.guest = Some(GuestRuntime {
            os: guest.os,
            architecture: guest.architecture,
            execution_mode: GuestExecutionMode::Wasm,
            accelerator: None,
        });
        profile.placement.guest_boot = Some(serde_json::from_value(serde_json::json!({
            "image":image, "max_cpus":1, "max_memory_mib":512,
        }))?);
        let mut heartbeat = worker_heartbeat("actual-owner", ProviderKind::DarwinVm, profile)?;
        heartbeat.dispatch_protocol = trogon_sandbox_contract::WorkerDispatchProtocol::TargetedV1;
        heartbeat.supports_lease_epoch = CapabilitySupport::Supported;
        registry.inject(heartbeat).await;
        let mut core = make_core_with_registry(mock_provider_response()?, registry, true)?;
        core.bus = Arc::new(AdmissionBus);
        let response = core.handle_lease_request(request.clone()).await;
        let LeaseResponse::Granted(grant) = response else {
            return Err(format!("actual dispatch failed: {response:?}").into());
        };
        let record = core.active_leases.get(&grant.lease_id).await?.ok_or("record missing")?;
        let journal = core
            .idempotency
            .get_attempt(&request.tenant, &request.idempotency_key)
            .await?
            .ok_or("journal missing")?;
        assert_eq!(record.status, LeaseStatus::Running);
        assert_eq!(journal, record);
        assert_eq!(record.worker_id.as_ref().map(WorkerId::as_str), Some("actual-owner"));
        let value = serde_json::to_value(record.dispatch_attempt.ok_or("attempt missing")?)?;
        assert_eq!(
            value
                .get("required_cpu_time_limit")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            required,
            "the actual targeted admission must journal its original requirement"
        );
    }
    Ok(())
}

#[tokio::test]
async fn broker_restart_without_active_projection_does_not_invent_cpu_enforcement() -> TestResult {
    let (core, mut request, record) = fixture(Some(true), GuestExecutionMode::Wasm, true).await?;
    strict(&mut request);
    let mut restarted = make_core(mock_provider_response()?)?;
    restarted.idempotency = core.idempotency.clone();
    restarted.named_leases = core.named_leases.clone();
    assert!(matches!(
        restarted.handle_lease_request(request.clone()).await,
        LeaseResponse::Denied(LeaseError::NoWorkerSatisfiesCapabilities { .. })
    ));
    assert!(restarted.active_leases.all().await?.is_empty());
    assert_eq!(
        restarted
            .idempotency
            .get_attempt(&request.tenant, &request.idempotency_key)
            .await?,
        Some(record)
    );
    Ok(())
}

/// A strict cpu requirement sends a provider that is never targeted by
/// preference to a targeted worker. The create reserves its quota before
/// that pick, so the targeted attempt must not charge it a second time.
#[tokio::test]
async fn strict_cpu_targeted_pick_of_an_untargeted_provider_charges_quota_once() -> TestResult {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    let mut request = make_request(vec![ProviderKind::Mock])?;
    strict(&mut request);
    let mut profile = default_capability_profile();
    profile.provider = ProviderKind::Mock;
    profile.resources.enforces_cpu_time_limit = CapabilitySupport::Supported;
    let mut heartbeat = worker_heartbeat("strict-owner", ProviderKind::Mock, profile)?;
    heartbeat.dispatch_protocol = trogon_sandbox_contract::WorkerDispatchProtocol::TargetedV1;
    heartbeat.supports_lease_epoch = CapabilitySupport::Supported;
    registry.inject(heartbeat).await;
    let mut core = make_core_with_registry(mock_provider_response()?, registry, true)?;
    core.bus = Arc::new(AdmissionBus);

    let response = core.handle_lease_request(request.clone()).await;
    let LeaseResponse::Granted(grant) = response else {
        return Err(format!("strict create failed: {response:?}").into());
    };
    let record = core.active_leases.get(&grant.lease_id).await?.ok_or("record missing")?;
    assert_eq!(record.worker_id.as_ref().map(WorkerId::as_str), Some("strict-owner"));
    assert_eq!(
        quota_usage(&core, &request.tenant).await?,
        (request.spec.cpu_seconds().get(), 1),
        "one create holds one reservation"
    );

    core.release_lease(grant.lease_id, CancelIntent::Release, LeaseReleasedReason::Cancelled)
        .await?;
    assert_eq!(
        quota_usage(&core, &request.tenant).await?,
        (0, 0),
        "release frees all of it"
    );
    Ok(())
}
