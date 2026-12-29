//! Executable ownership, role, version, and discovery policy for component boundaries.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

mod constants;
pub use constants::{BOUNDARY_INVENTORY, PACKAGE_SUPPORT};
use constants::{CORE_CAPABILITIES, SKILLS_EMBED_CAPABILITIES, TERMINAL_CAPABILITIES, TOOL_CAPABILITIES};

/// A communication point whose ownership is fixed by the component profiles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Boundary {
    /// ACP framing through the core guest's standard streams.
    Acp,
    /// Lifecycle initialization supplied by the embedder.
    LaunchConfiguration,
    /// Independent config, history, session, OAuth, and result stores.
    Persistence,
    /// Host tool catalog and invocation.
    HostTools,
    /// Admitted workspace file reads for a tool component.
    WorkspaceFileRead,
    /// Admitted workspace file mutations for a tool component.
    WorkspaceFileMutation,
    /// Workspace search and context discovery.
    WorkspaceSearch,
    /// Captured command execution for an embed guest.
    CapturedCommand,
    /// Host-owned subprocesses for a tool component.
    ProcessSpawn,
    /// PTY sessions for a tool component.
    PtySession,
    /// Desktop opens of an approved URL or path for a tool component.
    DesktopOpen,
    /// Outbound HTTP through WASI HTTP, including a tool component's `http-tool` client.
    OutboundHttp,
    /// Account and credential workflow.
    Authentication,
    /// Configured MCP client broker.
    McpClient,
    /// MCP progress, elicitation, and invalidation.
    McpInteraction,
    /// Per-request repository context.
    RequestContext,
    /// Project instruction discovery.
    Instructions,
    /// Aggregated future knowledge-service surface.
    KnowledgeServices,
    /// Managed skill catalog, reads, preparation, and mutations.
    SkillService,
    /// Profile-scoped memory storage.
    MemoryService,
    /// Provider-backed public web search.
    WebSearch,
    /// Policy-constrained public URL retrieval.
    WebFetch,
    /// Retained large tool results.
    ResultArtifacts,
    /// Image capture and typed media artifacts.
    MediaArtifacts,
    /// Permission and ordinary questions.
    Interaction,
    /// In-guest terminal sound cues.
    NotificationCue,
    /// Basic diagnostics over the host-owned stderr stream.
    TraceDiagnostics,
    /// An optional native notification presentation sink.
    HostNotificationSink,
    /// Subagents and background work.
    SupervisedTasks,
    /// Optional tool component execution.
    ToolRole,
    /// Optional model provider component execution.
    ProviderRole,
    /// Optional hook component execution.
    HookRole,
    /// Optional MCP server component execution.
    McpServerRole,
}

/// Where one side of a boundary executes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Location {
    /// Code inside an active embed guest.
    EmbedGuest,
    /// The native host or embedder.
    NativeHost,
    /// A separately instantiated role component.
    RoleComponent,
}

/// Whether this repository currently supports a boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundarySupport {
    /// The crossing is implemented by an active profile.
    Active,
    /// The ABI is validated, but no loader or adapter activates it.
    ContractOnly,
    /// The proposed crossing is not part of a supported profile.
    Unsupported,
}

/// One authoritative ownership decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoundaryOwnership {
    /// The communication point.
    pub boundary: Boundary,
    /// The side that initiates the operation.
    pub caller: Location,
    /// The side that owns the service and its effects.
    pub service: Location,
    /// Its current activation state.
    pub support: BoundarySupport,
}

const fn active(boundary: Boundary, caller: Location, service: Location) -> BoundaryOwnership {
    BoundaryOwnership {
        boundary,
        caller,
        service,
        support: BoundarySupport::Active,
    }
}

const fn unsupported(boundary: Boundary, caller: Location, service: Location) -> BoundaryOwnership {
    BoundaryOwnership {
        boundary,
        caller,
        service,
        support: BoundarySupport::Unsupported,
    }
}

const fn active_role(boundary: Boundary) -> BoundaryOwnership {
    BoundaryOwnership {
        boundary,
        caller: Location::NativeHost,
        service: Location::RoleComponent,
        support: BoundarySupport::Active,
    }
}

/// A separately versioned first-party WIT package.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContractPackage {
    /// `trogonstack:trogonai` lifecycle and embed contracts.
    Embed,
    /// `trogonstack:trogonai-tool`.
    Tool,
    /// `trogonstack:trogonai-provider`.
    Provider,
    /// `trogonstack:trogonai-hook`.
    Hook,
    /// `trogonstack:trogonai-harness-mcp`.
    Mcp,
    /// `trogonstack:trogonai-context`.
    Context,
    /// `trogonstack:trogonai-invocation`.
    Invocation,
    /// `trogonstack:trogonai-lsp`.
    Lsp,
}

impl ContractPackage {
    /// Returns the canonical WIT package name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Embed => "trogonstack:trogonai",
            Self::Tool => "trogonstack:trogonai-tool",
            Self::Provider => "trogonstack:trogonai-provider",
            Self::Hook => "trogonstack:trogonai-hook",
            Self::Mcp => "trogonstack:trogonai-mcp",
            Self::Context => "trogonstack:trogonai-context",
            Self::Invocation => "trogonstack:trogonai-invocation",
            Self::Lsp => "trogonstack:trogonai-lsp",
        }
    }
}

/// A WIT package version, independent of the Rust workspace version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContractVersion {
    /// Breaking contract generation.
    pub major: u16,
    /// Additive contract generation.
    pub minor: u16,
    /// Compatible correction.
    pub patch: u16,
}

impl ContractVersion {
    /// The package version implemented by the current bindings.
    pub const V0_1_0: Self = Self {
        major: 0,
        minor: 1,
        patch: 0,
    };

    /// The contract generation `trogonai-hook` reached when it gained `prepare-request`.
    pub const V0_3_0: Self = Self {
        major: 0,
        minor: 3,
        patch: 0,
    };
}

/// An exact package compatibility declaration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackageSupport {
    /// The independently versioned package.
    pub package: ContractPackage,
    /// The only version implemented by this host.
    pub version: ContractVersion,
    /// Whether the package has an active host adapter and loader.
    pub activation: PackageActivation,
}

/// Whether a WIT package is executable in the current host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageActivation {
    /// Generated bindings, linker wiring, and lifecycle are active.
    Active,
    /// Contracts validate, but registration is deliberately disabled.
    ContractOnly,
}

/// A hook event whose failure semantics the future role adapter must preserve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookEvent {
    /// A guard before validation, permission review, and execution.
    PreToolUse,
    /// A handler for a candidate terminal response.
    Stop,
    /// An observer after the turn outcome has been accepted.
    PostTurnEnd,
    /// An observer after a foreground decision starts waiting.
    AttentionRequired,
    /// An observer before a turn opens.
    TurnStart,
    /// An observer after a session becomes the live one.
    SessionStart,
    /// An observer before the live session ends.
    SessionEnd,
    /// A handler that may replace a turn's instructions before its first request.
    PrepareRequest,
}

/// A component failure observed by the host while dispatching a hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookFailure {
    /// The guest returned a typed handler error.
    Returned,
    /// Component execution trapped.
    Trap,
    /// The host deadline elapsed.
    Timeout,
    /// The invocation was cancelled.
    Cancelled,
    /// The guest returned an invalid or oversized action.
    InvalidOutput,
}

/// The only safe continuation after a hook component fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookFailureAction {
    /// Refuse the pending effect without invoking another guard.
    DenyEffect,
    /// Diagnose the failure and continue with the next configured handler.
    SkipHandler,
}

/// Returns the failure action a future hook adapter must use.
///
/// Every failure mode has the same event-specific result. In particular, a
/// trap or timeout in a pre-tool guard cannot become permission to run a tool.
#[must_use]
pub const fn hook_failure_action(event: HookEvent, _failure: HookFailure) -> HookFailureAction {
    match event {
        HookEvent::PreToolUse => HookFailureAction::DenyEffect,
        HookEvent::Stop
        | HookEvent::PostTurnEnd
        | HookEvent::AttentionRequired
        | HookEvent::TurnStart
        | HookEvent::SessionStart
        | HookEvent::SessionEnd
        | HookEvent::PrepareRequest => HookFailureAction::SkipHandler,
    }
}

/// Why a component cannot register capabilities with this host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegistrationError {
    /// The component names a different package than its role owns.
    WrongPackage,
    /// The package version has no corresponding generated bindings and adapter.
    IncompatibleVersion,
    /// This package is intentionally contract-only.
    ContractOnly,
}

/// A host-loadable component role outside the embed worlds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComponentRole {
    /// A tool implementation.
    Tool,
    /// A model provider.
    Provider,
    /// An agent lifecycle hook.
    Hook,
    /// An in-process MCP server.
    McpServer,
    /// A Language Server Protocol client.
    LanguageServer,
}

impl ComponentRole {
    /// The WIT package that owns this role's imports, exports, and types.
    #[must_use]
    pub const fn package(self) -> ContractPackage {
        match self {
            Self::Tool => ContractPackage::Tool,
            Self::Provider => ContractPackage::Provider,
            Self::Hook => ContractPackage::Hook,
            Self::McpServer => ContractPackage::Mcp,
            Self::LanguageServer => ContractPackage::Lsp,
        }
    }
}

/// The one version of `package` this host implements, if it implements any.
#[must_use]
pub fn supported_version(package: ContractPackage) -> Option<ContractVersion> {
    PACKAGE_SUPPORT
        .iter()
        .find(|support| support.package == package)
        .map(|support| support.version)
}

/// Validates package identity and version before any capability registration.
pub fn validate_registration(package: ContractPackage, version: ContractVersion) -> Result<(), RegistrationError> {
    let support = PACKAGE_SUPPORT
        .iter()
        .find(|support| support.package == package)
        .ok_or(RegistrationError::WrongPackage)?;
    if support.version != version {
        return Err(RegistrationError::IncompatibleVersion);
    }
    match support.activation {
        PackageActivation::Active => Ok(()),
        PackageActivation::ContractOnly => Err(RegistrationError::ContractOnly),
    }
}

/// Validates a role manifest before a loader may register its capabilities.
pub fn validate_role_registration(
    role: ComponentRole,
    package: ContractPackage,
    version: ContractVersion,
) -> Result<(), RegistrationError> {
    if role.package() != package {
        return Err(RegistrationError::WrongPackage);
    }
    validate_registration(package, version)
}

/// One operation whose declaration, grant, and availability are independent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Capability {
    /// Read and update the public config projection.
    ConfigStore,
    /// Read and append prompt history.
    PromptHistory,
    /// Read and commit durable sessions.
    SessionStore,
    /// Read and commit OAuth state.
    OauthStore,
    /// Retain and read large tool results.
    ResultStore,
    /// Discover host tools.
    ToolCatalog,
    /// Invoke a tool returned by the current catalog.
    ToolCall,
    /// Observe workspace identity and repository facts.
    WorkspaceInfo,
    /// Execute a captured workspace command.
    WorkspaceExecute,
    /// Read clipboard text.
    ClipboardRead,
    /// Write clipboard text.
    ClipboardWrite,
    /// Open a URL through the desktop host.
    UrlOpen,
    /// Use the terminal host interface.
    Terminal,
    /// Send outbound requests through WASI HTTP.
    OutboundHttp,
    /// Read host-owned transient workspace and repository context.
    WorkspaceContext,
    /// Discover and select host-owned project instructions.
    Instructions,
    /// Request a host-mediated human decision.
    Interaction,
    /// Read or mutate the managed skill catalog.
    SkillService,
    /// Read or mutate admitted profile memory.
    MemoryService,
    /// Search the public web through a configured provider.
    WebSearch,
    /// Fetch a public URL through product destination policy.
    WebFetch,
    /// Use the injected host-owned configured MCP client broker.
    McpClient,
    /// Execute one request through a separately admitted provider component.
    ProviderTurn,
}

impl Capability {
    /// Every operation understood by this host, including unsupported ones.
    pub const ALL: [Self; 23] = [
        Self::ConfigStore,
        Self::PromptHistory,
        Self::SessionStore,
        Self::OauthStore,
        Self::ResultStore,
        Self::ToolCatalog,
        Self::ToolCall,
        Self::WorkspaceInfo,
        Self::WorkspaceExecute,
        Self::ClipboardRead,
        Self::ClipboardWrite,
        Self::UrlOpen,
        Self::Terminal,
        Self::OutboundHttp,
        Self::WorkspaceContext,
        Self::Instructions,
        Self::Interaction,
        Self::SkillService,
        Self::MemoryService,
        Self::WebSearch,
        Self::WebFetch,
        Self::McpClient,
        Self::ProviderTurn,
    ];
}

/// Active component profile whose imports declare capabilities.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComponentProfile {
    /// Headless ACP guest.
    Core,
    /// Interactive terminal guest.
    Terminal,
    /// Typed embed guest, with the same imports as core.
    Embed,
    /// Opt-in typed embed guest with bounded host-supplied skills.
    SkillsEmbed,
    /// Standalone tool role guest (`pure-tool`, `workspace-read-tool`, `workspace-mutation-tool`, `search-tool`, `process-tool`, `pty-tool`, `http-tool`, `desktop-tool`).
    Tool,
    /// Credential-free model provider with no tool-call grant.
    Provider,
}

/// A monotonic authority generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct AuthorityEpoch(u64);

impl AuthorityEpoch {
    /// Returns the numeric generation for persistence or diagnostics.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Debug)]
struct AuthorityState {
    granted: BTreeSet<Capability>,
    available: BTreeSet<Capability>,
}

/// Mutable host authority that invalidates snapshots whenever a grant changes.
#[derive(Clone, Debug)]
pub struct CapabilityAuthority {
    profile: ComponentProfile,
    epoch: Arc<AtomicU64>,
    state: Arc<RwLock<AuthorityState>>,
}

/// Why a catalog mutation was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapabilityError {
    /// The profile does not import this operation.
    Undeclared,
    /// Availability cannot precede a grant.
    NotGranted,
}

impl CapabilityAuthority {
    /// Creates an authority with no grants. Declared imports are still visible.
    #[must_use]
    pub fn new(profile: ComponentProfile) -> Self {
        Self {
            profile,
            epoch: Arc::new(AtomicU64::new(0)),
            state: Arc::new(RwLock::new(AuthorityState {
                granted: BTreeSet::new(),
                available: BTreeSet::new(),
            })),
        }
    }

    /// Grants one declared operation without claiming its backing service is ready.
    pub fn grant(&self, capability: Capability) -> Result<AuthorityEpoch, CapabilityError> {
        self.require_declared(capability)?;
        let mut state = self.state.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.granted.insert(capability) {
            return Ok(self.advance());
        }
        Ok(self.epoch())
    }

    /// Records whether a granted operation is currently usable.
    pub fn set_available(&self, capability: Capability, available: bool) -> Result<AuthorityEpoch, CapabilityError> {
        self.require_declared(capability)?;
        let mut state = self.state.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !state.granted.contains(&capability) {
            return Err(CapabilityError::NotGranted);
        }
        let changed = if available {
            state.available.insert(capability)
        } else {
            state.available.remove(&capability)
        };
        if changed {
            return Ok(self.advance());
        }
        Ok(self.epoch())
    }

    /// Revokes one operation and invalidates every older catalog snapshot.
    pub fn revoke(&self, capability: Capability) -> Result<AuthorityEpoch, CapabilityError> {
        self.require_declared(capability)?;
        let mut state = self.state.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        let changed = state.granted.remove(&capability) | state.available.remove(&capability);
        if changed {
            return Ok(self.advance());
        }
        Ok(self.epoch())
    }

    /// Returns an immutable snapshot bound to the current authority generation.
    #[must_use]
    pub fn snapshot(&self) -> CapabilityCatalog {
        let state = self.state.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        CapabilityCatalog {
            profile: self.profile,
            epoch: self.epoch(),
            granted: state.granted.clone(),
            available: state.available.clone(),
        }
    }

    /// Returns the current authority generation.
    #[must_use]
    pub fn epoch(&self) -> AuthorityEpoch {
        AuthorityEpoch(self.epoch.load(Ordering::SeqCst))
    }

    fn require_declared(&self, capability: Capability) -> Result<(), CapabilityError> {
        declared_capabilities(self.profile)
            .contains(&capability)
            .then_some(())
            .ok_or(CapabilityError::Undeclared)
    }

    fn advance(&self) -> AuthorityEpoch {
        AuthorityEpoch(self.epoch.fetch_add(1, Ordering::SeqCst) + 1)
    }
}

/// Immutable discovery result. Operations are advertised only while available.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityCatalog {
    profile: ComponentProfile,
    epoch: AuthorityEpoch,
    granted: BTreeSet<Capability>,
    available: BTreeSet<Capability>,
}

impl CapabilityCatalog {
    /// The profile whose imports form the declared set.
    #[must_use]
    pub const fn profile(&self) -> ComponentProfile {
        self.profile
    }

    /// The authority generation this catalog represents.
    #[must_use]
    pub const fn epoch(&self) -> AuthorityEpoch {
        self.epoch
    }

    /// Whether the profile declares an operation at all.
    #[must_use]
    pub fn declared(&self, capability: Capability) -> bool {
        declared_capabilities(self.profile).contains(&capability)
    }

    /// Whether current host policy grants an operation.
    #[must_use]
    pub fn granted(&self, capability: Capability) -> bool {
        self.granted.contains(&capability)
    }

    /// Whether the granted backing service is currently usable.
    #[must_use]
    pub fn available(&self, capability: Capability) -> bool {
        self.available.contains(&capability)
    }

    /// Operations safe to advertise to the guest or embedding client.
    pub fn advertised(&self) -> impl Iterator<Item = Capability> + '_ {
        self.available.iter().copied()
    }

    /// Complete state for discovery, including known but undeclared operations.
    pub fn states(&self) -> impl Iterator<Item = CapabilityState> + '_ {
        Capability::ALL.into_iter().map(|operation| CapabilityState {
            operation,
            declared: self.declared(operation),
            granted: self.granted(operation),
            available: self.available(operation),
        })
    }

    /// Whether no authority change has invalidated this catalog.
    #[must_use]
    pub fn is_current(&self, authority: &CapabilityAuthority) -> bool {
        self.profile == authority.profile && self.epoch == authority.epoch()
    }
}

/// One operation's declared, granted, and live state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapabilityState {
    /// The operation being described.
    pub operation: Capability,
    /// Whether the selected component profile imports the operation.
    pub declared: bool,
    /// Whether host policy grants it.
    pub granted: bool,
    /// Whether its backing service is currently usable.
    pub available: bool,
}

/// Capabilities declared by one active world's imports.
#[must_use]
pub const fn declared_capabilities(profile: ComponentProfile) -> &'static [Capability] {
    match profile {
        ComponentProfile::Core | ComponentProfile::Embed => CORE_CAPABILITIES,
        ComponentProfile::SkillsEmbed => SKILLS_EMBED_CAPABILITIES,
        ComponentProfile::Terminal => TERMINAL_CAPABILITIES,
        ComponentProfile::Tool => TOOL_CAPABILITIES,
        ComponentProfile::Provider => &[Capability::ProviderTurn],
    }
}

#[cfg(test)]
mod tests;
