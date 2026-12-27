use trogon_sandbox_contract::{IsolationTier, PlacementCapability, ResourceRange, WorkerDispatchProtocol};

use super::*;

const BASE_IMAGE: &str = "alpine:3.22";

/// A registry where the only worker with a free slot is a wasmkernel worker holding `BASE_IMAGE`.
async fn only_wasmkernel_is_free() -> anyhow::Result<Arc<InMemoryWorkerRegistry>> {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));

    let mut profile = default_capability_profile();
    profile.provider = ProviderKind::Wasmkernel;
    profile.placement = PlacementCapability {
        template: Some(BASE_IMAGE.to_owned()),
        ..PlacementCapability::provider_image_only()
    };
    // Every sandbox of a wasmkernel worker has one size, and a request has to match it.
    let memory_mib = make_request(vec![ProviderKind::Wasmkernel])?.spec.memory_mib().get();
    profile.resources.memory_mib = Some(ResourceRange::new(memory_mib, memory_mib)?);
    let mut wasmkernel = worker_heartbeat("wasmkernel-w1", ProviderKind::Wasmkernel, profile)?;
    wasmkernel.dispatch_protocol = WorkerDispatchProtocol::TargetedV1;
    wasmkernel.supports_lease_epoch = CapabilitySupport::Supported;
    registry.inject(wasmkernel).await;

    let mut profile = default_capability_profile();
    profile.provider = ProviderKind::LocalDocker;
    let mut docker = worker_heartbeat("docker-w1", ProviderKind::LocalDocker, profile)?;
    docker.capacity.current_leases = docker.capacity.max_concurrent_leases;
    registry.inject(docker).await;

    Ok(registry)
}

fn core_on(bus: Arc<CapturingBus>, registry: Arc<InMemoryWorkerRegistry>) -> anyhow::Result<BrokerCore> {
    CoreParts {
        worker_registry: registry,
        config: BrokerConfig {
            enforce_worker_registry: true,
            ..default_config()
        },
        ..CoreParts::new(bus)
    }
    .build()
}

fn image_request(providers: &[ProviderKind], tier: Option<IsolationTier>, image: &str) -> anyhow::Result<LeaseRequest> {
    let mut request = edit_request_spec(make_request(providers.to_vec())?, |parts| {
        parts.image = SandboxImage::Registry {
            reference: OciImageRef::parse_unqualified(image),
            pull_secret: None,
        };
    })?;
    request.isolation_tier = tier;
    Ok(request)
}

#[tokio::test]
async fn a_lease_that_names_only_wasmkernel_is_dispatched_to_its_worker() -> TestResult {
    let bus = Arc::new(CapturingBus::new(mock_provider_response()?));
    let core = core_on(bus.clone(), only_wasmkernel_is_free().await?)?;

    let response = core
        .handle_lease_request(image_request(&[ProviderKind::Wasmkernel], None, BASE_IMAGE)?)
        .await;

    assert!(
        matches!(&response, LeaseResponse::Granted(granted) if granted.provider == ProviderKind::Wasmkernel),
        "{response:?}"
    );
    let payload = locked(&bus.last_payload)?.clone().ok_or("nothing was dispatched")?;
    let dispatch: trogon_sandbox_contract::ProviderDispatchPayload = serde_json::from_slice(&payload)?;
    let target = dispatch.target.ok_or("the dispatch named no worker")?;
    assert_eq!(target.worker_id.as_str(), "wasmkernel-w1");
    Ok(())
}

#[tokio::test]
async fn a_lease_that_does_not_name_wasmkernel_alone_never_reaches_it() -> TestResult {
    let discovered = [ProviderKind::Wasmkernel, ProviderKind::LocalDocker];
    let discovered_last = [ProviderKind::LocalDocker, ProviderKind::Wasmkernel];
    for (lease, providers, tier) in [
        ("default", &[][..], None),
        ("image only, discovered providers", &discovered[..], None),
        ("image only, wasmkernel discovered last", &discovered_last[..], None),
        ("emulated tier only", &[][..], Some(IsolationTier::EmulatedVm)),
        (
            "emulated tier, discovered providers",
            &discovered[..],
            Some(IsolationTier::EmulatedVm),
        ),
        (
            "container tier, discovered providers",
            &discovered[..],
            Some(IsolationTier::Container),
        ),
        (
            "micro VM tier, discovered providers",
            &discovered[..],
            Some(IsolationTier::MicroVm),
        ),
        (
            "emulated tier with wasmkernel named",
            &[ProviderKind::Wasmkernel][..],
            Some(IsolationTier::EmulatedVm),
        ),
    ] {
        let bus = Arc::new(CapturingBus::new(mock_provider_response()?));
        let core = core_on(bus.clone(), only_wasmkernel_is_free().await?)?;

        let response = core
            .handle_lease_request(image_request(providers, tier, BASE_IMAGE)?)
            .await;

        assert!(matches!(response, LeaseResponse::Denied(_)), "{lease}: {response:?}");
        assert!(locked(&bus.last_payload)?.is_none(), "{lease}: a worker was asked");
    }
    Ok(())
}

#[tokio::test]
async fn a_wasmkernel_lease_for_an_image_the_worker_does_not_hold_is_denied() -> TestResult {
    let bus = Arc::new(CapturingBus::new(mock_provider_response()?));
    let core = core_on(bus.clone(), only_wasmkernel_is_free().await?)?;

    let response = core
        .handle_lease_request(image_request(&[ProviderKind::Wasmkernel], None, "python:3-slim")?)
        .await;

    assert!(matches!(response, LeaseResponse::Denied(_)), "{response:?}");
    assert!(locked(&bus.last_payload)?.is_none(), "a worker was asked");
    Ok(())
}

#[tokio::test]
async fn a_wasmkernel_lease_with_a_host_mount_is_refused_before_dispatch() -> TestResult {
    let bus = Arc::new(CapturingBus::new(mock_provider_response()?));
    let mut core = core_on(bus.clone(), only_wasmkernel_is_free().await?)?;
    let allow_list = Arc::new(crate::host_mount_policy::InMemoryHostMountAllowList::new());
    allow_list
        .insert(
            &TenantId::new("test-tenant")?,
            crate::host_mount_policy::TenantHostMountPolicy {
                path_prefixes: vec!["/srv/workspaces".to_string()],
            },
        )
        .await;
    core.host_mount_allowlist = allow_list;
    let mut request = make_host_mount_request(vec![ProviderKind::Wasmkernel], "/srv/workspaces/acme/repo")?;
    request.spec = with_image(
        &request.spec,
        SandboxImage::Registry {
            reference: OciImageRef::parse_unqualified(BASE_IMAGE),
            pull_secret: None,
        },
    )
    .map_err(|error| format!("{error:?}"))?;

    let response = core.handle_lease_request(request).await;

    assert!(
        matches!(&response, LeaseResponse::Denied(LeaseError::InvalidSpec { reason }) if reason.contains("host_mount")),
        "{response:?}"
    );
    assert!(locked(&bus.last_payload)?.is_none(), "a worker was asked");
    Ok(())
}
