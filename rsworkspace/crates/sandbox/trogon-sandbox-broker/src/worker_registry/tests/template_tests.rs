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
