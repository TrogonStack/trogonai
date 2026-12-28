use trogon_sandbox_contract::ResourceRange;

use super::*;

/// The providers whose workers each accept one configured template.
const TEMPLATE_PROVIDERS: [ProviderKind; 7] = [
    ProviderKind::Agent37,
    ProviderKind::Celesto,
    ProviderKind::Instabox,
    ProviderKind::Proxmox,
    ProviderKind::Space,
    ProviderKind::Virtax,
    ProviderKind::Wasmkernel,
];
const MEMORY_MIB: u32 = 1908;

async fn inject_worker(
    registry: &InMemoryWorkerRegistry,
    provider: ProviderKind,
    worker_id: &str,
    template: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut beat = hb(worker_id, provider, 0, 4, Duration::ZERO)?;
    beat.profile.provider = provider;
    beat.profile.placement.template = template.map(str::to_owned);
    if matches!(
        provider,
        ProviderKind::Celesto | ProviderKind::Virtax | ProviderKind::Wasmkernel
    ) {
        beat.profile.resources.memory_mib = Some(ResourceRange::new(MEMORY_MIB, MEMORY_MIB)?);
    }
    beat.dispatch_protocol = WorkerDispatchProtocol::TargetedV1;
    registry.inject(beat).await;
    Ok(())
}

/// The worker picked for a lease of `image`, or `None` when the broker leaves the choice to the shared queue.
async fn picked_worker(
    registry: &InMemoryWorkerRegistry,
    provider: ProviderKind,
    image: serde_json::Value,
) -> Result<Result<Option<String>, ProviderSelectionError>, Box<dyn std::error::Error>> {
    let tenant = TenantId::new("template-tenant")?;
    let spec: SandboxSpec = serde_json::from_value(json!({
        "image": image,
        "workspace": {"empty": {}},
        "env": {},
        "cpu_seconds": 60,
        "memory_mib": MEMORY_MIB,
    }))?;
    let constraints = WorkerSelectionConstraints {
        guest_spec: Some((&tenant, &spec)),
        ..Default::default()
    };
    let selected = select_provider_with_constraints(registry, &[provider], None, None, constraints).await;
    Ok(selected.map(|selection| selection.worker_id.map(|worker| worker.as_str().to_owned())))
}

fn template_image(template: &str) -> serde_json::Value {
    json!({"kind": "registry", "reference": {"registry": "", "repository": template}})
}

#[tokio::test]
async fn a_lease_goes_to_the_worker_that_serves_its_template() -> Result<(), Box<dyn std::error::Error>> {
    let mut picked = Vec::new();
    for provider in TEMPLATE_PROVIDERS {
        let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
        inject_worker(&registry, provider, "a-alpha", Some("alpha")).await?;
        inject_worker(&registry, provider, "b-beta", Some("beta")).await?;
        let worker = picked_worker(&registry, provider, template_image("beta"))
            .await?
            .map_err(|error| format!("{provider:?}: {error:?}"))?;
        picked.push((provider, worker));
    }

    assert_eq!(
        picked,
        TEMPLATE_PROVIDERS.map(|provider| (provider, Some("b-beta".to_owned())))
    );
    Ok(())
}

#[tokio::test]
async fn no_worker_is_picked_when_none_serves_the_image() -> Result<(), Box<dyn std::error::Error>> {
    for provider in TEMPLATE_PROVIDERS {
        let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
        inject_worker(&registry, provider, "a-alpha", Some("alpha")).await?;
        for image in [
            template_image("beta"),
            json!({"kind": "snapshot_tag", "tag": {"tenant": "template-tenant", "name": "alpha"}, "artifact_type": ArtifactType::HyperlightSnapshotV1}),
        ] {
            let picked = picked_worker(&registry, provider, image.clone()).await?;
            assert!(
                matches!(picked, Err(ProviderSelectionError::NoProviderAvailable)),
                "{provider:?} picked {picked:?} for {image}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_worker_that_advertises_no_template_takes_any_image() -> Result<(), Box<dyn std::error::Error>> {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    inject_worker(&registry, ProviderKind::Fly, "fly", None).await?;

    let picked = picked_worker(&registry, ProviderKind::Fly, template_image("beta"))
        .await?
        .map_err(|error| format!("{error:?}"))?;

    assert_eq!(picked.as_deref(), Some("fly"));
    Ok(())
}

#[tokio::test]
async fn a_default_image_does_not_restrict_what_a_worker_is_given() -> Result<(), Box<dyn std::error::Error>> {
    for provider in [ProviderKind::Firecracker, ProviderKind::LocalDocker] {
        let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
        let mut beat = hb("worker", provider, 0, 4, Duration::ZERO)?;
        beat.profile.provider = provider;
        beat.profile.placement.default_image = Some("alpha".to_owned());
        beat.supports_lease_epoch = CapabilitySupport::Supported;
        beat.dispatch_protocol = WorkerDispatchProtocol::TargetedV1;
        registry.inject(beat).await;

        for image in [
            template_image("beta"),
            json!({"kind": "snapshot_tag", "tag": {"tenant": "template-tenant", "name": "alpha"}, "artifact_type": ArtifactType::FirecrackerSnapshotV1}),
        ] {
            let picked = picked_worker(&registry, provider, image.clone()).await?;
            assert_eq!(
                picked.map_err(|error| format!("{provider:?} {image}: {error:?}"))?,
                Some("worker".to_owned())
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn live_workers_include_a_full_worker_and_leave_out_a_stale_one() -> Result<(), Box<dyn std::error::Error>> {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    registry
        .inject(hb("full", ProviderKind::Fly, 4, 4, Duration::ZERO)?)
        .await;
    registry
        .inject(hb("free", ProviderKind::Fly, 0, 4, Duration::ZERO)?)
        .await;
    registry
        .inject(hb("stale", ProviderKind::Fly, 0, 4, Duration::from_secs(31))?)
        .await;

    let mut live: Vec<String> = registry
        .live_workers()
        .await
        .iter()
        .map(|worker| worker.worker_id.as_str().to_owned())
        .collect();
    live.sort();

    assert_eq!(live, ["free", "full"]);
    Ok(())
}

#[tokio::test]
async fn the_broker_places_each_providers_create_spec_on_its_worker() -> Result<(), Box<dyn std::error::Error>> {
    use trogon_sandbox_contract::ProviderOffering;

    for provider in TEMPLATE_PROVIDERS {
        let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
        inject_worker(&registry, provider, "worker", Some("guest:base")).await?;
        let offering = ProviderOffering::merge(
            provider,
            registry.live_workers().await.iter().map(|worker| &worker.profile),
        )
        .ok_or("no offering")?;
        let mut request = serde_json::to_value(offering.create_spec.ok_or("no create_spec")?)?;
        let fields = request.as_object_mut().ok_or("not an object")?;
        fields.insert("network_policy".to_owned(), json!("deny_all"));
        fields.insert("workspace".to_owned(), json!({"empty": {}}));
        fields.insert("env".to_owned(), json!({}));
        let spec: SandboxSpec = serde_json::from_value(request)?;
        let tenant = TenantId::new("create-spec-tenant")?;
        let constraints = WorkerSelectionConstraints {
            guest_spec: Some((&tenant, &spec)),
            ..Default::default()
        };

        let selected = select_provider_with_constraints(&*registry, &[provider], None, None, constraints)
            .await
            .map_err(|error| format!("{provider:?}: {error:?}"))?;

        assert_eq!(selected.worker_id.as_ref().map(WorkerId::as_str), Some("worker"));
    }
    Ok(())
}
