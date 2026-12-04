use trogon_sandbox_contract::SandboxImage;

use super::SubstrateError;

/// The tenant image a template is built from.
pub(super) fn image_reference(image: &SandboxImage) -> Result<String, SubstrateError> {
    // Every variant but a registry image means "start from an artifact we produced", and this
    // provider cannot: an actor is created from a substrate `SnapshotRef` the control plane
    // owns, never from an OCI artifact.
    let kind = match image {
        SandboxImage::Registry { reference, .. } => return Ok(reference.allowlist_string()),
        SandboxImage::Snapshot { .. } => "a snapshot artifact",
        SandboxImage::SnapshotTag { .. } => "a snapshot tag",
        SandboxImage::HyperlightModule { .. } => "a hyperlight module",
        SandboxImage::NativeSnapshot { .. } => "a native provider snapshot",
    };
    Err(SubstrateError::InvalidSpec(format!(
        "the substrate provider starts actors from registry images only, got {kind}"
    )))
}
