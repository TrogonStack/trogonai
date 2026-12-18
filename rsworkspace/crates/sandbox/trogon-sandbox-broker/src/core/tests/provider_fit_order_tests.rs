use super::*;

/// A live legacy worker of `provider` whose vendor ends a lease after `max_lifetime` seconds.
async fn inject_live(
    registry: &InMemoryWorkerRegistry,
    provider: ProviderKind,
    max_lifetime: Option<u32>,
) -> anyhow::Result<()> {
    let mut profile = default_capability_profile();
    profile.provider = provider;
    profile.lifecycle.max_lease_lifetime_seconds = max_lifetime;
    registry
        .inject(worker_heartbeat(&format!("{provider:?}-w1"), provider, profile)?)
        .await;
    Ok(())
}

async fn granted_provider(
    registry: Arc<InMemoryWorkerRegistry>,
    pref: Vec<ProviderKind>,
) -> anyhow::Result<ProviderKind> {
    let core = make_core_with_registry(mock_provider_response()?, registry, false)?;
    match core.handle_lease_request(make_request(pref)?).await {
        LeaseResponse::Granted(granted) => Ok(granted.provider),
        other => anyhow::bail!("lease was not granted: {other:?}"),
    }
}

#[tokio::test]
async fn an_image_only_lease_skips_a_live_first_provider_that_cannot_run_it() -> TestResult {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    // The request asks for 300 s; the first provider's only worker stops leases at 60 s.
    inject_live(&registry, ProviderKind::V8Wasm, Some(60)).await?;
    inject_live(&registry, ProviderKind::Subprocess, None).await?;

    let provider = granted_provider(registry, vec![ProviderKind::V8Wasm, ProviderKind::Subprocess]).await?;

    assert_eq!(provider, ProviderKind::Subprocess);
    Ok(())
}

#[tokio::test]
async fn an_unenforced_registry_still_trusts_a_first_provider_it_knows_nothing_about() -> TestResult {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    inject_live(&registry, ProviderKind::Subprocess, None).await?;

    let provider = granted_provider(registry, vec![ProviderKind::V8Wasm, ProviderKind::Subprocess]).await?;

    assert_eq!(provider, ProviderKind::V8Wasm);
    Ok(())
}

#[tokio::test]
async fn when_no_listed_provider_fits_the_first_still_gets_the_lease() -> TestResult {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    inject_live(&registry, ProviderKind::V8Wasm, Some(60)).await?;
    inject_live(&registry, ProviderKind::Subprocess, Some(60)).await?;

    let provider = granted_provider(registry, vec![ProviderKind::V8Wasm, ProviderKind::Subprocess]).await?;

    assert_eq!(provider, ProviderKind::V8Wasm);
    Ok(())
}
