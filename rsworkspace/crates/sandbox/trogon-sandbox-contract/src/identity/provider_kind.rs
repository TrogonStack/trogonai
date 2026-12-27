use serde::{Deserialize, Serialize};

/// Provider identity carried in sandbox wire messages.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    K8sMicroVm,
    Subprocess,
    LocalDocker,
    DockerSandboxes,
    Daytona,
    Modal,
    Hyperlight,
    V8Wasm,
    DarwinVm,
    KubeVirt,
    AzureContainerApps,
    Substrate,
    Firecracker,
    Proxmox,
    Fly,
    E2b,
    Vercel,
    Space,
    Agent37,
    Instabox,
    Celesto,
    Virtax,
    Wasmcloud,
    Wasmkernel,
    Mock,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationTier {
    /// Software CPU emulation makes no hardware-backed isolation claim.
    EmulatedVm,
    Container,
    Bwrap,
    UserSpaceKernel,
    MicroVm,
    FullVm,
    WasmMicroVm,
}

impl IsolationTier {
    /// Providers eligible for a generic request at this tier.
    ///
    /// This is an implicit-placement list, not the inverse of
    /// [`ProviderKind::isolation_tiers`]: a provider that requires an
    /// explicit sole-provider request can be omitted here.
    pub fn providers_supporting(self) -> &'static [ProviderKind] {
        match self {
            Self::EmulatedVm => &[ProviderKind::DarwinVm],
            Self::Container => &[
                ProviderKind::Subprocess,
                ProviderKind::LocalDocker,
                ProviderKind::Daytona,
            ],
            Self::Bwrap => &[ProviderKind::Subprocess],
            Self::UserSpaceKernel => &[
                ProviderKind::K8sMicroVm,
                ProviderKind::Substrate,
                ProviderKind::Modal,
                ProviderKind::Agent37,
            ],
            Self::MicroVm => &[
                ProviderKind::K8sMicroVm,
                ProviderKind::AzureContainerApps,
                ProviderKind::Substrate,
                ProviderKind::Firecracker,
                ProviderKind::Fly,
                ProviderKind::Proxmox,
                ProviderKind::E2b,
                ProviderKind::Vercel,
                ProviderKind::Space,
                ProviderKind::DarwinVm,
                ProviderKind::DockerSandboxes,
                ProviderKind::Instabox,
            ],
            Self::FullVm => &[ProviderKind::KubeVirt, ProviderKind::Proxmox],
            Self::WasmMicroVm => &[ProviderKind::V8Wasm, ProviderKind::Hyperlight, ProviderKind::DarwinVm],
        }
    }
}

impl ProviderKind {
    pub fn isolation_tiers(self) -> &'static [IsolationTier] {
        match self {
            Self::Subprocess => &[IsolationTier::Container, IsolationTier::Bwrap],
            Self::LocalDocker | Self::Daytona => &[IsolationTier::Container],
            Self::DockerSandboxes => &[IsolationTier::MicroVm],
            Self::Modal | Self::Agent37 => &[IsolationTier::UserSpaceKernel],
            Self::K8sMicroVm => &[IsolationTier::UserSpaceKernel, IsolationTier::MicroVm],
            Self::AzureContainerApps => &[IsolationTier::MicroVm],
            Self::Substrate => &[IsolationTier::UserSpaceKernel, IsolationTier::MicroVm],
            Self::DarwinVm => &[
                IsolationTier::MicroVm,
                IsolationTier::WasmMicroVm,
                IsolationTier::EmulatedVm,
            ],
            Self::Firecracker => &[IsolationTier::MicroVm],
            Self::Fly | Self::E2b | Self::Vercel | Self::Space => &[IsolationTier::MicroVm],
            Self::Proxmox => &[IsolationTier::MicroVm, IsolationTier::FullVm],
            Self::Instabox | Self::Celesto => &[IsolationTier::MicroVm],
            Self::KubeVirt | Self::Virtax => &[IsolationTier::FullVm],
            Self::Hyperlight | Self::V8Wasm => &[IsolationTier::WasmMicroVm],
            // In-process Wasm on the operator's host, always leased by explicit provider
            // target; it advertises no tier for placement.
            Self::Wasmcloud => &[],
            // CPU emulation backs no hardware tier, and `EmulatedVm` callers expect a Darwin guest.
            Self::Wasmkernel => &[],
            Self::Mock => &[
                IsolationTier::Container,
                IsolationTier::Bwrap,
                IsolationTier::UserSpaceKernel,
                IsolationTier::MicroVm,
                IsolationTier::FullVm,
                IsolationTier::WasmMicroVm,
                IsolationTier::EmulatedVm,
            ],
        }
    }

    pub fn supports_tier(self, tier: IsolationTier) -> bool {
        self.isolation_tiers().contains(&tier)
    }
}
