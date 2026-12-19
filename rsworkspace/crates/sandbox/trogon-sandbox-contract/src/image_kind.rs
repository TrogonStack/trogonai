use serde::{Deserialize, Serialize};

/// What a registry image reference points at: an OCI Linux container image or a Wasm component.
///
/// A registry reference alone does not say which, so a worker lists the kinds it boots in
/// [`PlacementCapability::image_kinds`](crate::PlacementCapability::image_kinds) and a request
/// names the one it needs in [`CapabilityRequirements::image_kind`](crate::CapabilityRequirements::image_kind).
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageKind {
    Container,
    WasmComponent,
}
