use super::*;
use trogon_sandbox_contract::ImageKind;

/// A live legacy worker of `provider` whose vendor ends a lease after `max_lifetime` seconds and that boots only
/// registry images of `image_kinds` (any kind when empty).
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
    registry
        .inject(worker_heartbeat(&format!("{provider:?}-w1"), provider, profile)?)
        .await;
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
