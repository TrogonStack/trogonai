use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use crate::{BootMode, GuestTarget, PlatformOptions, ProviderCapabilityProfile, ProviderKind, SandboxImage};

const DEFAULT_CPU_SECONDS: NonZeroU32 = NonZeroU32::new(3600).unwrap();
const DEFAULT_MEMORY_MIB: u32 = 512;

/// The provider-specific part of a [`SandboxSpec`](crate::SandboxSpec). A client adds its own policy
/// fields on top, so it needs no rules of its own about any provider.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct CreateSpec {
    pub image: SandboxImage,
    pub cpu_seconds: NonZeroU32,
    pub memory_mib: NonZeroU32,
    pub boot_mode: BootMode,
    #[serde(default, skip_serializing_if = "PlatformOptions::is_default")]
    pub platform: PlatformOptions,
}

impl CreateSpec {
    /// Builds the spec for `image`, sized to what the worker's profile states.
    pub(crate) fn new(kind: ProviderKind, profile: &ProviderCapabilityProfile, image: SandboxImage) -> Option<Self> {
        let placement = &profile.placement;
        let mut memory_mib = DEFAULT_MEMORY_MIB;
        if let Some(range) = profile.resources.memory_mib {
            memory_mib = memory_mib.clamp(range.min(), range.max());
        }
        let mut platform = PlatformOptions::default();
        // A worker that pins a boot image only takes leases that name the guest it runs.
        if let Some(boot) = &placement.guest_boot {
            memory_mib = memory_mib.min(boot.max_memory_mib.get());
            platform.guest = placement.guest.map(|runtime| GuestTarget {
                os: runtime.os,
                architecture: runtime.architecture,
                execution_mode: Some(runtime.execution_mode),
                accelerator: runtime.accelerator,
            });
        }
        Some(Self {
            image,
            cpu_seconds: DEFAULT_CPU_SECONDS,
            memory_mib: NonZeroU32::new(memory_mib)?,
            boot_mode: kind.boot_mode(),
            platform,
        })
    }
}
