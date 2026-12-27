use trogon_sandbox_contract::ResourceRange;

use super::*;

/// The worker picked among two that differ only in the size of their sandboxes.
async fn picked(memory_mib: u32) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    for (worker_id, memory_mib) in [("a-small", 512), ("b-large", 1024)] {
        let mut beat = hb(worker_id, ProviderKind::Wasmkernel, 0, 4, Duration::ZERO)?;
        beat.profile.provider = ProviderKind::Wasmkernel;
        beat.profile.placement.template = Some("alpine".to_owned());
        beat.profile.resources.memory_mib = Some(ResourceRange::new(memory_mib, memory_mib)?);
        beat.dispatch_protocol = WorkerDispatchProtocol::TargetedV1;
        registry.inject(beat).await;
    }
    let tenant = TenantId::new("wasmkernel-tenant")?;
    let spec: SandboxSpec = serde_json::from_value(json!({
        "image": {"kind": "registry", "reference": {"registry": "", "repository": "alpine"}},
        "workspace": {"empty": {}},
        "env": {},
        "cpu_seconds": 60,
        "memory_mib": memory_mib,
    }))?;
    let constraints = WorkerSelectionConstraints {
        guest_spec: Some((&tenant, &spec)),
        ..Default::default()
    };
    let selected =
        select_provider_with_constraints(registry.as_ref(), &[ProviderKind::Wasmkernel], None, None, constraints).await;
    Ok(selected
        .ok()
        .and_then(|selection| selection.worker_id)
        .map(|worker| worker.as_str().to_owned()))
}

#[tokio::test]
async fn a_wasmkernel_lease_goes_to_the_worker_with_its_size() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(picked(512).await?.as_deref(), Some("a-small"));
    assert_eq!(picked(1024).await?.as_deref(), Some("b-large"));
    assert_eq!(picked(2048).await?, None);
    Ok(())
}
