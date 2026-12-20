use trogon_sandbox_contract::{CapabilityRequirements, ImageKind, PlacementCapability, ProviderKind, SandboxImage};

use super::WorkerRegistry;

/// Whether `provider` has a live worker that satisfies `requirements` and likely takes `image`.
///
/// When `requirements` state an image kind, they settle the kind and nothing is guessed.
pub(super) async fn has_likely_worker(
    registry: &dyn WorkerRegistry,
    provider: ProviderKind,
    requirements: Option<&CapabilityRequirements>,
    image: &SandboxImage,
) -> bool {
    if refuses_image(provider, image) {
        return false;
    }
    if requirements.is_some_and(|requirements| requirements.image_kind.is_some()) {
        return registry.any_eligible(provider, requirements).await;
    }
    registry
        .eligible_for(provider, requirements)
        .await
        .iter()
        .any(|worker| likely_boots(&worker.profile.placement, image))
}

/// Whether workers of `provider` refuse `image` whatever their profile says.
///
/// wasmCloud and V8 workers advertise the same image kinds and artifact types, but only wasmCloud
/// refuses every image that is not a registry image, so the provider is what tells them apart.
fn refuses_image(provider: ProviderKind, image: &SandboxImage) -> bool {
    provider == ProviderKind::Wasmcloud && !matches!(image, SandboxImage::Registry { .. })
}

fn likely_boots(placement: &PlacementCapability, image: &SandboxImage) -> bool {
    holds_image(placement, image) || likely_kind(image).is_none_or(|kind| placement.boots_image_kind(kind))
}

/// Whether the worker's configured template allows `image`. A worker that advertises one boots nothing else.
pub(super) fn template_allows(placement: &PlacementCapability, image: &SandboxImage) -> bool {
    placement.template.is_none() || holds_image(placement, image)
}

/// Whether `image` is exactly the template or the pinned boot image the worker advertises.
fn holds_image(placement: &PlacementCapability, image: &SandboxImage) -> bool {
    let SandboxImage::Registry { reference, .. } = image else {
        return false;
    };
    placement
        .guest_boot
        .as_ref()
        .is_some_and(|boot| boot.image == *reference)
        || placement
            .template
            .as_ref()
            .is_some_and(|template| *template == reference.allowlist_string())
}

/// The kind an image most likely is when the request does not state one.
///
/// Only the manifest tells a container image from a Wasm component, so a registry image is taken for
/// the common case. An OCI repository name cannot start with `/`, so one that does is a host path. A
/// snapshot does not record the kind of its source.
fn likely_kind(image: &SandboxImage) -> Option<ImageKind> {
    match image {
        SandboxImage::Registry { reference, .. } if reference.repository.starts_with('/') => {
            Some(ImageKind::ProviderImage)
        }
        SandboxImage::Registry { .. } => Some(ImageKind::Container),
        SandboxImage::HyperlightModule { .. } => Some(ImageKind::WasmComponent),
        SandboxImage::Snapshot { .. } | SandboxImage::SnapshotTag { .. } | SandboxImage::NativeSnapshot { .. } => None,
    }
}
