use trogon_sandbox_contract::{CapabilityRequirements, ProviderKind, SandboxImage};

use super::WorkerRegistry;
use super::image_fit::has_likely_worker;

/// Moves to the end of `provider_pref` every provider with no live worker that
/// satisfies `requirements` and likely takes `image`, keeping the caller's order
/// otherwise. What an image is can only be guessed from its reference, so an
/// enforced registry lets the guess order providers but never refuse one.
pub async fn try_unlikely_last(
    registry: &dyn WorkerRegistry,
    provider_pref: &mut Vec<ProviderKind>,
    requirements: Option<&CapabilityRequirements>,
    image: &SandboxImage,
) {
    if provider_pref.len() < 2 {
        return;
    }
    let mut likely = Vec::with_capacity(provider_pref.len());
    let mut unlikely = Vec::new();
    for provider in provider_pref.drain(..) {
        if has_likely_worker(registry, provider, requirements, image).await {
            likely.push(provider);
        } else {
            unlikely.push(provider);
        }
    }
    likely.append(&mut unlikely);
    *provider_pref = likely;
}
