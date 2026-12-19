use trogon_sandbox_contract::{CapabilityRequirements, ProviderKind, SandboxImage};

use super::WorkerRegistry;

/// Whether workers of `provider` refuse `image` whatever their profile says.
///
/// wasmCloud and V8 workers advertise the same image kinds and artifact types, but only wasmCloud
/// refuses every image that is not a registry image, so the provider is what tells them apart.
fn refuses_image(provider: ProviderKind, image: &SandboxImage) -> bool {
    provider == ProviderKind::Wasmcloud && !matches!(image, SandboxImage::Registry { .. })
}

/// Drops from `provider_pref` every provider the registry has a live worker for
/// but no live worker that satisfies `requirements` and takes `image`, unless
/// that would leave nothing. A provider with no live worker is kept in place:
/// with the worker registry unenforced the broker still dispatches to it on
/// trust. So the first remaining entry is the caller's first choice that is
/// not known to be unable to run the request.
pub async fn drop_known_unfit(
    registry: &dyn WorkerRegistry,
    provider_pref: &mut Vec<ProviderKind>,
    requirements: &CapabilityRequirements,
    image: &SandboxImage,
) {
    if provider_pref.len() < 2 {
        return;
    }
    let live: Vec<ProviderKind> = registry
        .list_capability_profiles()
        .await
        .into_iter()
        .map(|profile| profile.provider)
        .collect();
    let mut kept = Vec::with_capacity(provider_pref.len());
    for provider in provider_pref.iter().copied() {
        let live = live.contains(&provider);
        if live && refuses_image(provider, image) {
            continue;
        }
        if !live || registry.any_eligible(provider, Some(requirements)).await {
            kept.push(provider);
        }
    }
    if !kept.is_empty() {
        *provider_pref = kept;
    }
}
