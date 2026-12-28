use serde::{Deserialize, Serialize};

use crate::{CapabilitySupport, EnvDigest, ImageKind};

/// Where a worker can place a sandbox and whether it accepts vendor options.
///
/// The default offers no region choice and no passthrough, which is what a local worker declares.
#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct PlacementCapability {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest: Option<crate::GuestRuntime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_boot: Option<crate::GuestBootProfile>,
    /// Regions in the vendor's own naming. Empty means the worker offers no region choice.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub regions: Vec<String>,
    /// The worker honours validated vendor-native lease options.
    #[serde(default)]
    pub supports_native_passthrough: CapabilitySupport,
    /// The execution environment this worker runs. A restore naming one belongs on a worker
    /// advertising the same digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_digest: Option<EnvDigest>,
    /// The single configured template this worker accepts, in the provider's own naming.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// The image the worker is configured with when it also accepts other images or snapshots.
    /// It is informational and must never affect routing: a worker limited to one image says so
    /// with `template`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_image: Option<String>,
    /// The kinds of registry image this worker boots. Empty means not stated, so the broker
    /// treats the worker as able to boot any kind.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_kinds: Vec<ImageKind>,
}

impl PlacementCapability {
    /// The placement of a worker that boots only Wasm components, with nothing else stated.
    pub fn wasm_component_only() -> Self {
        Self {
            image_kinds: vec![ImageKind::WasmComponent],
            ..Self::default()
        }
    }

    /// The placement of a worker that boots only OCI container images, with nothing else stated.
    pub fn container_only() -> Self {
        Self {
            image_kinds: vec![ImageKind::Container],
            ..Self::default()
        }
    }

    /// The placement of a worker that boots only what it already holds, with nothing else stated.
    pub fn provider_image_only() -> Self {
        Self {
            image_kinds: vec![ImageKind::ProviderImage],
            ..Self::default()
        }
    }

    /// Whether this worker can boot a registry image of `kind`. A worker that states no kinds may.
    pub fn boots_image_kind(&self, kind: ImageKind) -> bool {
        self.image_kinds.is_empty() || self.image_kinds.contains(&kind)
    }
}
