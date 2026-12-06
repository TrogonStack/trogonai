use trogon_sandbox_contract::ResourceRange;

use super::*;

fn celesto_profile(memory_mib: u32, template: &str) -> Result<ProviderCapabilityProfile, Box<dyn std::error::Error>> {
    let mut profile = default_capability_profile();
    profile.provider = ProviderKind::Celesto;
    profile.isolation.default_tier = IsolationTier::MicroVm;
    profile.isolation.supported_tiers = vec![IsolationTier::MicroVm];
    profile.resources.memory_mib = Some(ResourceRange::new(memory_mib, memory_mib)?);
    profile.placement.template = Some(template.to_owned());
    Ok(profile)
}

async fn inject_celesto_worker(
    registry: &InMemoryWorkerRegistry,
    worker_id: &str,
    profile: ProviderCapabilityProfile,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut beat = hb(worker_id, ProviderKind::Celesto, 0, 4, Duration::ZERO)?;
    beat.profile = profile;
    beat.capacity.capabilities = WorkerCapabilities::from(&beat.profile);
    beat.dispatch_protocol = WorkerDispatchProtocol::TargetedV1;
    beat.supports_lease_epoch = CapabilitySupport::Supported;
    registry.inject(beat).await;
    Ok(())
}

fn celesto_spec(memory_mib: u32, template: &str) -> Result<SandboxSpec, Box<dyn std::error::Error>> {
    Ok(serde_json::from_value(json!({
        "image": {"kind": "registry", "reference": {"registry": "", "repository": template}},
        "workspace": {"empty": {}},
        "env": {},
        "cpu_seconds": 60,
        "memory_mib": memory_mib,
    }))?)
}

#[tokio::test]
async fn celesto_selection_matches_fixed_memory_before_worker_id_order() -> Result<(), Box<dyn std::error::Error>> {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    inject_celesto_worker(&registry, "a-micro", celesto_profile(1908, "scratch")?).await?;
    inject_celesto_worker(&registry, "b-small", celesto_profile(3815, "scratch")?).await?;
    let tenant = TenantId::new("celesto-tenant")?;
    let spec = celesto_spec(3815, "scratch")?;

    let selected = select_provider_with_constraints(
        registry.as_ref(),
        &[ProviderKind::Celesto],
        None,
        None,
        WorkerSelectionConstraints {
            guest_spec: Some((&tenant, &spec)),
            ..Default::default()
        },
    )
    .await
    .map_err(|error| format!("{error:?}"))?;

    assert_eq!(
        selected.worker_id.as_ref().map(|worker| worker.as_str()),
        Some("b-small")
    );
    Ok(())
}

#[tokio::test]
async fn celesto_selection_matches_the_configured_template_before_worker_id_order()
-> Result<(), Box<dyn std::error::Error>> {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    inject_celesto_worker(&registry, "a-alpha", celesto_profile(1908, "alpha")?).await?;
    inject_celesto_worker(&registry, "b-beta", celesto_profile(1908, "beta")?).await?;
    let tenant = TenantId::new("celesto-tenant")?;
    let spec = celesto_spec(1908, "beta")?;

    let selected = select_provider_with_constraints(
        registry.as_ref(),
        &[ProviderKind::Celesto],
        None,
        None,
        WorkerSelectionConstraints {
            guest_spec: Some((&tenant, &spec)),
            ..Default::default()
        },
    )
    .await
    .map_err(|error| format!("{error:?}"))?;

    assert_eq!(
        selected.worker_id.as_ref().map(|worker| worker.as_str()),
        Some("b-beta")
    );
    Ok(())
}
