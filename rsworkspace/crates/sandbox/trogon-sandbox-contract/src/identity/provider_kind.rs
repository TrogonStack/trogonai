use serde::{Deserialize, Serialize};

use crate::BootMode;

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
    /// The name clients show for this provider.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::K8sMicroVm => "Kubernetes",
            Self::Subprocess => "Subprocess",
            Self::LocalDocker => "Local Docker",
            Self::DockerSandboxes => "Docker Sandboxes",
            Self::Daytona => "Daytona",
            Self::Modal => "Modal",
            Self::Hyperlight => "Hyperlight",
            Self::V8Wasm => "V8 / Wasmtime",
            Self::DarwinVm => "Native Darwin",
            Self::KubeVirt => "KubeVirt",
            Self::AzureContainerApps => "Azure Container Apps",
            Self::Substrate => "Agent Substrate",
            Self::Firecracker => "Firecracker",
            Self::Proxmox => "Proxmox",
            Self::Fly => "Fly.io",
            Self::E2b => "E2B",
            Self::Vercel => "Vercel",
            Self::Space => "SPACE",
            Self::Agent37 => "Agent37",
            Self::Instabox => "InstaBox",
            Self::Celesto => "Celesto",
            Self::Virtax => "Virtax",
            Self::Wasmcloud => "wasmCloud",
            Self::Wasmkernel => "wasmkernel",
            Self::Mock => "Memory",
        }
    }

    /// The boot mode a new lease uses. A worker that runs only the image's own entrypoint refuses
    /// a bare boot.
    pub fn boot_mode(self) -> BootMode {
        match self {
            Self::Celesto | Self::Virtax | Self::Wasmcloud => BootMode::EntrypointDefault,
            Self::K8sMicroVm
            | Self::Subprocess
            | Self::LocalDocker
            | Self::DockerSandboxes
            | Self::Daytona
            | Self::Modal
            | Self::Hyperlight
            | Self::V8Wasm
            | Self::DarwinVm
            | Self::KubeVirt
            | Self::AzureContainerApps
            | Self::Substrate
            | Self::Firecracker
            | Self::Proxmox
            | Self::Fly
            | Self::E2b
            | Self::Vercel
            | Self::Space
            | Self::Agent37
            | Self::Instabox
            | Self::Wasmkernel
            | Self::Mock => BootMode::Bare,
        }
    }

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
