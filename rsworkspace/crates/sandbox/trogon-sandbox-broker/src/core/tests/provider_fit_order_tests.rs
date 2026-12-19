use super::*;
use trogon_sandbox_contract::{CapabilityRequirements, ImageKind, PlacementCapability};

/// A live worker of `provider` whose vendor ends a lease after `max_lifetime` seconds and that boots only
/// registry images of `image_kinds` (any kind when empty). It uses targeted dispatch only where the provider
/// requires it.
async fn inject_live(
    registry: &InMemoryWorkerRegistry,
    provider: ProviderKind,
    max_lifetime: Option<u32>,
    image_kinds: &[ImageKind],
) -> anyhow::Result<()> {
    let mut profile = default_capability_profile();
    profile.provider = provider;
    profile.lifecycle.max_lease_lifetime_seconds = max_lifetime;
    profile.placement.image_kinds = image_kinds.to_vec();
    let mut heartbeat = worker_heartbeat(&format!("{provider:?}-w1"), provider, profile)?;
    if crate::worker_registry::requires_targeted_dispatch(provider) {
        heartbeat.dispatch_protocol = trogon_sandbox_contract::WorkerDispatchProtocol::TargetedV1;
    }
    registry.inject(heartbeat).await;
    Ok(())
}

async fn granted_provider(
    registry: Arc<InMemoryWorkerRegistry>,
    pref: Vec<ProviderKind>,
    enforce_worker_registry: bool,
) -> anyhow::Result<ProviderKind> {
    let core = make_core_with_registry(mock_provider_response()?, registry, enforce_worker_registry)?;
    match core.handle_lease_request(make_request(pref)?).await {
        LeaseResponse::Granted(granted) => Ok(granted.provider),
        other => anyhow::bail!("lease was not granted: {other:?}"),
    }
}

#[tokio::test]
async fn an_image_only_lease_skips_a_live_first_provider_that_cannot_run_it() -> TestResult {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    // The request asks for 300 s; the first provider's only worker stops leases at 60 s.
    inject_live(&registry, ProviderKind::V8Wasm, Some(60), &[]).await?;
    inject_live(&registry, ProviderKind::Subprocess, None, &[]).await?;

    let provider = granted_provider(registry, vec![ProviderKind::V8Wasm, ProviderKind::Subprocess], false).await?;

    assert_eq!(provider, ProviderKind::Subprocess);
    Ok(())
}

#[tokio::test]
async fn an_unenforced_registry_still_trusts_a_first_provider_it_knows_nothing_about() -> TestResult {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    inject_live(&registry, ProviderKind::Subprocess, None, &[]).await?;

    let provider = granted_provider(registry, vec![ProviderKind::V8Wasm, ProviderKind::Subprocess], false).await?;

    assert_eq!(provider, ProviderKind::V8Wasm);
    Ok(())
}

#[tokio::test]
async fn when_no_listed_provider_fits_the_first_still_gets_the_lease() -> TestResult {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    inject_live(&registry, ProviderKind::V8Wasm, Some(60), &[]).await?;
    inject_live(&registry, ProviderKind::Subprocess, Some(60), &[]).await?;

    let provider = granted_provider(registry, vec![ProviderKind::V8Wasm, ProviderKind::Subprocess], false).await?;

    assert_eq!(provider, ProviderKind::V8Wasm);
    Ok(())
}

#[tokio::test]
async fn a_registry_image_skips_a_live_first_provider_that_boots_only_wasm_components() -> TestResult {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    inject_live(&registry, ProviderKind::V8Wasm, None, &[ImageKind::WasmComponent]).await?;
    inject_live(&registry, ProviderKind::Subprocess, None, &[]).await?;

    let provider = granted_provider(registry, vec![ProviderKind::V8Wasm, ProviderKind::Subprocess], false).await?;

    assert_eq!(provider, ProviderKind::Subprocess);
    Ok(())
}

#[tokio::test]
async fn a_wasm_component_lease_skips_a_live_first_provider_that_boots_only_containers() -> TestResult {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    let container_kinds = PlacementCapability::container_only().image_kinds;
    inject_live(&registry, ProviderKind::LocalDocker, None, &container_kinds).await?;
    inject_live(&registry, ProviderKind::V8Wasm, None, &[ImageKind::WasmComponent]).await?;
    let core = make_core_with_registry(mock_provider_response()?, registry, false)?;
    let mut request = make_request(vec![ProviderKind::LocalDocker, ProviderKind::V8Wasm])?;
    request.required_capabilities = Some(CapabilityRequirements {
        image_kind: Some(ImageKind::WasmComponent),
        ..Default::default()
    });

    let response = core.handle_lease_request(request).await;

    match response {
        LeaseResponse::Granted(granted) => assert_eq!(granted.provider, ProviderKind::V8Wasm),
        other => return Err(format!("lease was not granted: {other:?}").into()),
    }
    Ok(())
}

fn hyperlight_module() -> anyhow::Result<SandboxImage> {
    Ok(SandboxImage::HyperlightModule {
        reference: OciArtifactRef {
            registry: "registry.trogon.internal".to_string(),
            repository: "modules/echo".to_string(),
            digest: test_digest()?,
            artifact_type: ArtifactType::HyperlightSnapshotV1,
        },
    })
}

/// The provider granted a Hyperlight module lease when every provider in `pref` has a live worker with its real
/// image kinds and the registry is not enforced.
async fn hyperlight_module_provider(pref: Vec<ProviderKind>) -> anyhow::Result<ProviderKind> {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    for provider in pref.iter().copied() {
        let placement = match provider {
            ProviderKind::LocalDocker => PlacementCapability::container_only(),
            _ => PlacementCapability::wasm_component_only(),
        };
        inject_live(&registry, provider, None, &placement.image_kinds).await?;
    }
    let core = make_core_with_registry(mock_provider_response()?, registry, false)?;
    let image = hyperlight_module()?;
    let request = edit_request_spec(make_request(pref)?, |parts| parts.image = image)?;
    match core.handle_lease_request(request).await {
        LeaseResponse::Granted(granted) => Ok(granted.provider),
        other => anyhow::bail!("lease was not granted: {other:?}"),
    }
}

#[tokio::test]
async fn a_hyperlight_module_skips_a_live_first_provider_that_boots_only_containers() -> TestResult {
    let provider = hyperlight_module_provider(vec![ProviderKind::LocalDocker, ProviderKind::Hyperlight]).await?;

    assert_eq!(provider, ProviderKind::Hyperlight);
    Ok(())
}

#[tokio::test]
async fn a_hyperlight_module_skips_a_live_wasmcloud_worker_listed_first() -> TestResult {
    let provider = hyperlight_module_provider(vec![ProviderKind::Wasmcloud, ProviderKind::Hyperlight]).await?;

    assert_eq!(provider, ProviderKind::Hyperlight);
    Ok(())
}

#[tokio::test]
async fn a_hyperlight_module_skips_a_live_wasmcloud_worker_listed_after_a_container_provider() -> TestResult {
    let pref = vec![
        ProviderKind::LocalDocker,
        ProviderKind::Wasmcloud,
        ProviderKind::Hyperlight,
    ];

    assert_eq!(hyperlight_module_provider(pref).await?, ProviderKind::Hyperlight);
    Ok(())
}

#[tokio::test]
async fn a_hyperlight_module_stays_on_a_first_v8_worker() -> TestResult {
    let provider = hyperlight_module_provider(vec![ProviderKind::V8Wasm, ProviderKind::Hyperlight]).await?;

    assert_eq!(provider, ProviderKind::V8Wasm);
    Ok(())
}

#[tokio::test]
async fn the_provider_list_is_kept_when_no_live_provider_takes_a_hyperlight_module() -> TestResult {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    let container_kinds = PlacementCapability::container_only().image_kinds;
    inject_live(&registry, ProviderKind::Wasmcloud, None, &[ImageKind::WasmComponent]).await?;
    inject_live(&registry, ProviderKind::LocalDocker, None, &container_kinds).await?;
    let requirements = CapabilityRequirements {
        image_kind: Some(ImageKind::WasmComponent),
        ..Default::default()
    };
    let mut pref = vec![ProviderKind::Wasmcloud, ProviderKind::LocalDocker];

    crate::worker_registry::drop_known_unfit(registry.as_ref(), &mut pref, &requirements, &hyperlight_module()?).await;

    assert_eq!(pref, [ProviderKind::Wasmcloud, ProviderKind::LocalDocker]);
    Ok(())
}

#[tokio::test]
async fn a_worker_that_states_no_image_kinds_may_boot_a_registry_image() -> TestResult {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    inject_live(&registry, ProviderKind::V8Wasm, None, &[]).await?;
    inject_live(&registry, ProviderKind::Subprocess, None, &[]).await?;

    let provider = granted_provider(registry, vec![ProviderKind::V8Wasm, ProviderKind::Subprocess], false).await?;

    assert_eq!(provider, ProviderKind::V8Wasm);
    Ok(())
}

#[tokio::test]
async fn a_registry_image_still_goes_first_when_every_listed_provider_boots_only_wasm() -> TestResult {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    inject_live(&registry, ProviderKind::V8Wasm, None, &[ImageKind::WasmComponent]).await?;
    inject_live(&registry, ProviderKind::Wasmcloud, None, &[ImageKind::WasmComponent]).await?;

    let provider = granted_provider(registry, vec![ProviderKind::V8Wasm, ProviderKind::Wasmcloud], false).await?;

    assert_eq!(provider, ProviderKind::V8Wasm);
    Ok(())
}

#[tokio::test]
async fn an_enforced_registry_does_not_assume_a_registry_image_is_a_container() -> TestResult {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    inject_live(&registry, ProviderKind::V8Wasm, None, &[ImageKind::WasmComponent]).await?;

    let provider = granted_provider(registry, vec![ProviderKind::V8Wasm], true).await?;

    assert_eq!(provider, ProviderKind::V8Wasm);
    Ok(())
}
