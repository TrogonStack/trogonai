//! The boundary inventory, package support table and capability sets.

use super::{
    Boundary, BoundaryOwnership, Capability, ContractPackage, ContractVersion, Location, PackageActivation,
    PackageSupport, active, active_role, unsupported,
};

/// The complete boundary inventory used by the active and proposed profiles.
pub const BOUNDARY_INVENTORY: &[BoundaryOwnership] = &[
    active(Boundary::Acp, Location::NativeHost, Location::EmbedGuest),
    active(
        Boundary::LaunchConfiguration,
        Location::NativeHost,
        Location::EmbedGuest,
    ),
    active(Boundary::Persistence, Location::EmbedGuest, Location::NativeHost),
    active(Boundary::HostTools, Location::EmbedGuest, Location::NativeHost),
    active(
        Boundary::WorkspaceFileRead,
        Location::RoleComponent,
        Location::NativeHost,
    ),
    active(
        Boundary::WorkspaceFileMutation,
        Location::RoleComponent,
        Location::NativeHost,
    ),
    active(Boundary::WorkspaceSearch, Location::RoleComponent, Location::NativeHost),
    active(Boundary::CapturedCommand, Location::EmbedGuest, Location::NativeHost),
    active(Boundary::ProcessSpawn, Location::RoleComponent, Location::NativeHost),
    active(Boundary::PtySession, Location::RoleComponent, Location::NativeHost),
    active(Boundary::DesktopOpen, Location::RoleComponent, Location::NativeHost),
    active(Boundary::OutboundHttp, Location::EmbedGuest, Location::NativeHost),
    unsupported(Boundary::Authentication, Location::EmbedGuest, Location::NativeHost),
    unsupported(Boundary::McpClient, Location::EmbedGuest, Location::NativeHost),
    unsupported(Boundary::McpInteraction, Location::NativeHost, Location::EmbedGuest),
    active(Boundary::RequestContext, Location::EmbedGuest, Location::NativeHost),
    active(Boundary::Instructions, Location::EmbedGuest, Location::NativeHost),
    unsupported(Boundary::KnowledgeServices, Location::EmbedGuest, Location::NativeHost),
    active(Boundary::SkillService, Location::EmbedGuest, Location::NativeHost),
    unsupported(Boundary::MemoryService, Location::EmbedGuest, Location::NativeHost),
    unsupported(Boundary::WebSearch, Location::EmbedGuest, Location::NativeHost),
    unsupported(Boundary::WebFetch, Location::EmbedGuest, Location::NativeHost),
    active(Boundary::ResultArtifacts, Location::EmbedGuest, Location::NativeHost),
    active(Boundary::MediaArtifacts, Location::EmbedGuest, Location::NativeHost),
    active(Boundary::Interaction, Location::EmbedGuest, Location::EmbedGuest),
    active(Boundary::NotificationCue, Location::EmbedGuest, Location::EmbedGuest),
    active(Boundary::TraceDiagnostics, Location::EmbedGuest, Location::NativeHost),
    unsupported(
        Boundary::HostNotificationSink,
        Location::EmbedGuest,
        Location::NativeHost,
    ),
    active(Boundary::SupervisedTasks, Location::EmbedGuest, Location::EmbedGuest),
    active(Boundary::ToolRole, Location::NativeHost, Location::RoleComponent),
    active_role(Boundary::ProviderRole),
    active_role(Boundary::HookRole),
    active_role(Boundary::McpServerRole),
];

/// Supported package versions and activation state.
pub const PACKAGE_SUPPORT: &[PackageSupport] = &[
    PackageSupport {
        package: ContractPackage::Embed,
        version: ContractVersion::V0_1_0,
        activation: PackageActivation::Active,
    },
    PackageSupport {
        package: ContractPackage::Tool,
        version: ContractVersion::V0_1_0,
        activation: PackageActivation::Active,
    },
    PackageSupport {
        package: ContractPackage::Provider,
        version: ContractVersion::V0_1_0,
        activation: PackageActivation::Active,
    },
    PackageSupport {
        package: ContractPackage::Hook,
        version: ContractVersion::V0_3_0,
        activation: PackageActivation::Active,
    },
    PackageSupport {
        package: ContractPackage::Mcp,
        version: ContractVersion::V0_1_0,
        activation: PackageActivation::Active,
    },
    PackageSupport {
        package: ContractPackage::Context,
        version: ContractVersion::V0_1_0,
        activation: PackageActivation::Active,
    },
    PackageSupport {
        package: ContractPackage::Invocation,
        version: ContractVersion::V0_1_0,
        activation: PackageActivation::Active,
    },
    // The native host runs the language-server component through its own
    // engine; this runner registers it once it serves the role's process policy.
    PackageSupport {
        package: ContractPackage::Lsp,
        version: ContractVersion::V0_1_0,
        activation: PackageActivation::ContractOnly,
    },
];

pub(crate) const CORE_CAPABILITIES: &[Capability] = &[
    Capability::ConfigStore,
    Capability::PromptHistory,
    Capability::SessionStore,
    Capability::ResultStore,
    Capability::ToolCatalog,
    Capability::ToolCall,
    Capability::WorkspaceInfo,
    Capability::WorkspaceExecute,
    Capability::ClipboardRead,
    Capability::ClipboardWrite,
    Capability::UrlOpen,
    Capability::OutboundHttp,
    Capability::WorkspaceContext,
    Capability::Instructions,
    Capability::McpClient,
];

pub(crate) const SKILLS_EMBED_CAPABILITIES: &[Capability] = &[
    Capability::ConfigStore,
    Capability::PromptHistory,
    Capability::SessionStore,
    Capability::ResultStore,
    Capability::ToolCatalog,
    Capability::ToolCall,
    Capability::WorkspaceInfo,
    Capability::WorkspaceExecute,
    Capability::ClipboardRead,
    Capability::ClipboardWrite,
    Capability::UrlOpen,
    Capability::OutboundHttp,
    Capability::WorkspaceContext,
    Capability::Instructions,
    Capability::SkillService,
    Capability::McpClient,
];

pub(crate) const TERMINAL_CAPABILITIES: &[Capability] = &[
    Capability::ConfigStore,
    Capability::PromptHistory,
    Capability::SessionStore,
    Capability::ResultStore,
    Capability::ToolCatalog,
    Capability::ToolCall,
    Capability::WorkspaceInfo,
    Capability::WorkspaceExecute,
    Capability::ClipboardRead,
    Capability::ClipboardWrite,
    Capability::UrlOpen,
    Capability::Terminal,
    Capability::OutboundHttp,
    Capability::WorkspaceContext,
    Capability::Instructions,
    Capability::McpClient,
];

pub(crate) const TOOL_CAPABILITIES: &[Capability] = &[Capability::ToolCall];
