//! Wasmtime host for the `trogonstack:trogonai/core` and
//! `trogonstack:trogonai/terminal` component worlds.
//!
//! Build artifacts, then run a world. Omit `--native` for the default-deny
//! test host. Pass `--native` to map WIT stores onto `~/.trogonai-agent` and the current
//! workspace; optional flags ungate the clipboard, workspace execution, the
//! workspace file tools, URL opening, and outbound HTTPS (to every host, or
//! only to named hosts). Each is its own grant.
//!
//! With `--provider-component <path>`, a `stream-provider` component serves
//! model turns. Without `--native`, the terminal also gets a fresh in-memory
//! session for the lifetime of the process. See `docs/reference/harness/component-delivery.md`.
//!
//! ```text
//! mise run harness:components
//! cargo run -p trogonai-harness-wasmtime-host -- core target/components/trogonai-core.wasm
//! cargo run -p trogonai-harness-wasmtime-host -- terminal target/components/trogonai-term.wasm --native
//! cargo run -p trogonai-harness-wasmtime-host -- terminal target/components/trogonai-term.wasm --native --allow-workspace-files --file-tool-components target/components
//! cargo run -p trogonai-harness-wasmtime-host -- terminal target/components/trogonai-term.wasm --native --allow-workspace-execute
//! cargo run -p trogonai-harness-wasmtime-host -- terminal target/components/trogonai-term.wasm --native --allow-network-to models.example
//! cargo run -p trogonai-harness-wasmtime-host -- core target/components/trogonai-core.wasm --native --session-store memory --prompt-history none
//! cargo run -p trogonai-harness-wasmtime-host -- core target/components/trogonai-core.wasm --native --script-sandbox target/components/trogonai-script-sandbox.wasm
//! cargo run -p trogonai-harness-wasmtime-host -- core target/components/trogonai-core.wasm --native --session-store memory --provider-component target/components/trogonai-reference-provider.wasm --configuration '{"defaultModel":"reference/offline"}'
//! ```

#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "application_authority names AdmissionError, which persistence_authority defines, while persistence_authority holds the ApplicationAuthority that application_authority defines, so the two reference each other by design"
    )
)]

use std::collections::BTreeSet;
use std::future::Future;
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use http::uri::Scheme;

use wasmparser::{Validator, WasmFeatures};
use wasmtime::component::{Component, Linker, ResourceTable};
use wasmtime::{Config, Engine, OptLevel, Store, StoreLimits, Strategy, UpdateDeadline};
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};
use wasmtime_wasi_http::{WasiHttpCtx, WasiHttpCtxView, WasiHttpHooks, WasiHttpView};

pub mod application_authority;
mod artifact_service;
mod authority_reads;
/// Executable optional component roles with explicit host grants.
pub mod component_roles;
mod context_service;
mod definitions;
pub use definitions::{BuiltinDefinitions, DefinitionSource, DirectoryDefinitions, NoDefinitions};
pub mod durable_journal;
pub mod guest_journal;
pub mod headless;
pub mod hook_values;
pub mod host_mutations;
mod host_policies;
pub mod host_provider_adapter;
mod host_provider_binding;
pub mod host_provider_service;
mod host_skills;
pub use host_policies::HostLifecycleHooks;
pub mod hosted;
mod hosts;
mod json_object;
mod manager_errors;
mod manager_services;
mod persistence_authority;
mod persistence_resources;
pub use persistence_authority::AdmissionError;
pub mod mcp_broker;
pub mod mcp_conversion;
pub mod mcp_events;
mod mcp_host;
mod native_bootstrap;
mod native_host_tools;
pub mod native_journal;
mod native_provider;
mod native_storage;
mod native_terminal;
pub mod native_tool_roles;
pub mod provider_conversion;
mod relationship_records;
pub mod residency;
mod session_writers;
mod workspace_git_programs;
pub use language_service::LanguageOpenFn;
pub use session_writers::WriterBackend;
mod language_service;
mod scheduler_transactions;
mod script_service;
pub use scheduler_transactions::TransactionBackend;
mod storage;
mod telemetry_sink;
pub mod usage_http;

use core::trogonstack::trogonai::host_tools::RichContent;
use core::trogonstack::trogonai::host_tools::ToolError;
use core::trogonstack::trogonai::workspace::WorkspaceError;
pub use host_provider_service::{
    HostProviderBackend, HostProviderLease, HostProviderService, LeaseGeneration, ProviderLeaseBinding,
};
pub use native_bootstrap::{
    FILE_TOOL_COMPONENTS, FILE_TOOL_COMPONENTS_ENV, NativeBootstrapOptions, SessionStoreSelection, StoreSelection,
    native_host_state, native_host_state_with_compiled_tools, native_terminal_with_journal, settings_language_opener,
};
pub use native_storage::{
    ConfigWriter, LockedRevisionedSecretStore, NativeConfigBackend, NativeConfigWriteError, NativeHistoryBackend,
    NativeOauthBackend, NativeSessionBackend, RevisionedSecret, RevisionedSecretStore, TrogonaiConfigWriter,
};
pub use native_terminal::NativeTerminal;
pub use native_tool_roles::{CompiledToolRoles, EmptyToolComponentPathError, NativeToolRoles, ToolComponentPath};
pub use storage::{CONFIG_IDS, ConfigProjection, ConfigUpdate, admit_config_record};
pub use storage::{
    ConfigBackend, HistoryBackend, HostStores, InMemoryConfigBackend, InMemoryHistoryBackend, InMemoryOauthBackend,
    InMemoryResultBackend, InMemorySessionBackend, OauthBackend, ResultBackend, SessionBackend, StorageFuture,
    StoreScope, UnavailableConfigBackend, UnavailableHistoryBackend, UnavailableOauthBackend, UnavailableResultBackend,
    UnavailableSessionBackend, admit_session_record, durable_state_text, parse_session_revision,
};
pub use trogonai_harness_tool_roles::{
    AuthorityEpoch, BOUNDARY_INVENTORY, Boundary, BoundaryOwnership, BoundarySupport, Capability, CapabilityAuthority,
    CapabilityCatalog, CapabilityError, CapabilityState, ComponentProfile, ComponentRole, ContractPackage,
    ContractVersion, HookEvent, HookFailure, HookFailureAction, Location, PACKAGE_SUPPORT, PackageActivation,
    PackageSupport, RegistrationError, declared_capabilities, hook_failure_action, supported_version,
    validate_registration, validate_role_registration,
};
pub use trogonai_harness_tool_roles::{
    ByteBudget, Invocation, InvocationError, InvocationInfo, InvocationInput, InvocationRegistry, WorkspaceScopeId,
};
pub use trogonai_harness_tool_roles::{
    EPOCH_TICK, EpochTicker, EpochWorkerObserver, FORBIDDEN_IMPORTS, HostToolCallContext, INTERRUPTED, Interruption,
    NetworkGrant, ResourceBudget, RoleLoadError, check_component_imports, desktop_service, engine, forbidden_imports,
    http_service, invocation_adapter, load_component, process_service, pty_service, tool_role, tool_types,
    workspace_files, workspace_search,
};

/// Generated bindings for the `core` world.
#[allow(missing_docs)]
pub mod core;

/// Generated bindings for the contract-only provider component role.
#[allow(missing_docs)]
pub mod provider_component;

/// Generated bindings for host-owned OAuth storage outside the core world.
#[allow(missing_docs)]
pub mod oauth_storage;

/// Generated bindings for the contract-only configured MCP client role.
#[allow(missing_docs)]
pub mod mcp_client_component;

/// Generated bindings for the `terminal` world.
#[allow(missing_docs)]
pub mod terminal;
mod terminal_output;

/// Generated bindings for the `embed` world.
#[allow(missing_docs)]
pub mod embed;

/// Generated bindings for the opt-in `skills-embed` world.
#[allow(missing_docs)]
pub mod skills_embed;

/// Generated bindings for the `durable-embed` world.
#[allow(missing_docs)]
pub mod durable_embed;

/// Generated bindings for the opt-in `durable-bound-embed` world.
#[allow(missing_docs)]
pub mod durable_bound_embed;

/// Mutable host state shared by WASI and trogonai imports.
pub struct HostState {
    wasi: WasiCtx,
    http: WasiHttpCtx,
    http_hooks: Box<dyn WasiHttpHooks>,
    table: ResourceTable,
    policy: Arc<dyn HostPolicy>,
    stores: HostStores,
    store_scope: StoreScope,
    persistence_resources: persistence_resources::PersistenceResources,
    mutation_resources: host_mutations::MutationResources,
    journal_authority: Option<guest_journal::JournalAuthority>,
    durable_journal: durable_journal::JournalBindings,
    artifacts: artifact_service::ArtifactService,
    context: context_service::ContextService,
    provider: Option<Arc<host_provider_service::HostProviderService>>,
    mcp: Option<mcp_broker::McpBrokerHandle>,
    mcp_resources: mcp_host::McpResources,
    skills: Option<trogonai_harness_skills::SkillCatalog>,
    script_runs: script_service::ScriptRuns,
    language_runs: language_service::LanguageRuns,
    authority: CapabilityAuthority,
    invocations: InvocationRegistry,
    granted_capabilities: BTreeSet<Capability>,
    available_capabilities: BTreeSet<Capability>,
    clipboard: Option<String>,
    telemetry: Option<Arc<dyn trogonai_harness_telemetry::TelemetrySink>>,
    lifecycle_hooks: Option<HostLifecycleHooks>,
    model_call: Option<Arc<trogonai_harness_host_native::model_call_component::ModelCallComponent>>,
    contract_checker: Option<Arc<trogonai_harness_host_native::contract_checker::ContractCheckerComponent>>,
    contract_approver: Option<Arc<trogonai_harness_host_native::contract_approver::ContractApproverComponent>>,
    contract_binding: Option<host_policies::HostContractBinding>,
    definitions: Arc<dyn DefinitionSource>,
    limits: StoreLimits,
    interruption: Interruption,
}

impl Drop for HostState {
    fn drop(&mut self) {
        self.invocations.shutdown();
    }
}

/// A lifecycle runner cannot safely reenter the guest after a runtime failure.
///
/// The runner returns the original run failure with this context and drops its
/// owned store. Guest shutdown was not executed, and remote cancellation or
/// graceful guest cleanup is not implied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("guest shutdown is unavailable after a component runtime failure")]
pub struct GuestShutdownUnavailableError;

/// The former name of [`GuestShutdownUnavailableError`].
pub type GuestShutdownUnavailable = GuestShutdownUnavailableError;

/// One admitted workspace process execution.
#[derive(Clone, Debug)]
pub struct WorkspaceProcessRequest {
    /// Shell command admitted by the tool permission boundary.
    pub command: String,
    /// Command-specific timeout requested by the tool call.
    pub timeout: Duration,
    /// Remaining active-turn deadline, when present.
    pub deadline: Option<Duration>,
    /// Stops the process group when the call, stream, or host is dropped.
    pub cancel: trogonai_harness_host::CancelToken,
    /// Maximum bytes the caller accepts in the result.
    pub max_result_bytes: u64,
}

/// Injectable behavior for capabilities that are denied by default.
pub trait HostPolicy: Send + Sync + 'static {
    /// Authorizes access to the configuration store.
    fn config_access(&self) -> Result<(), core::trogonstack::trogonai::config_store::ConfigError> {
        Err(core::trogonstack::trogonai::config_store::ConfigError::Unavailable)
    }

    /// Authorizes access to the session store.
    fn session_access(&self) -> Result<(), core::trogonstack::trogonai::session_store::SessionError> {
        Err(core::trogonstack::trogonai::session_store::SessionError::Unavailable)
    }

    /// Authorizes access to the OAuth store.
    fn oauth_access(&self) -> Result<(), oauth_storage::trogonstack::trogonai::oauth_store::OauthStoreError> {
        Err(oauth_storage::trogonstack::trogonai::oauth_store::OauthStoreError::Unavailable)
    }

    /// Authorizes access to the in-memory clipboard.
    fn clipboard_access(&self) -> Result<(), core::trogonstack::trogonai::clipboard::ClipboardError> {
        Err(core::trogonstack::trogonai::clipboard::ClipboardError::Denied)
    }

    /// Reads text from the configured clipboard.
    fn clipboard_read(
        &self,
        current: Option<&str>,
    ) -> Result<Option<String>, core::trogonstack::trogonai::clipboard::ClipboardError> {
        self.clipboard_access()?;
        Ok(current.map(ToOwned::to_owned))
    }

    /// Writes text and returns the new in-memory value, when one is used.
    fn clipboard_write(
        &self,
        text: String,
    ) -> Result<Option<String>, core::trogonstack::trogonai::clipboard::ClipboardError> {
        self.clipboard_access()?;
        Ok(Some(text))
    }

    /// Returns tool definitions visible to the component.
    fn list_tools(
        &self,
    ) -> Result<
        Vec<core::trogonstack::trogonai::host_tools::Definition>,
        core::trogonstack::trogonai::host_tools::ToolError,
    > {
        Err(core::trogonstack::trogonai::host_tools::ToolError::Unavailable)
    }

    /// Selects a separately admitted configured mutation component workspace.
    fn component_mutation_workspace(
        &self,
        _request: &core::trogonstack::trogonai::host_tools::ToolCall,
    ) -> Result<host_mutations::MutationWorkspace, core::trogonstack::trogonai::host_tools::ToolError> {
        Err(core::trogonstack::trogonai::host_tools::ToolError::Denied)
    }

    /// Runs a configured component under one sealed, host-reviewed file change.
    fn call_staged_component_mutation(
        &self,
        _request: core::trogonstack::trogonai::host_tools::ToolCall,
        _context: HostToolCallContext,
        _approval: Arc<host_mutations::ComponentMutationApproval>,
    ) -> BoxFuture<
        '_,
        Result<core::trogonstack::trogonai::host_tools::ToolResult, core::trogonstack::trogonai::host_tools::ToolError>,
    > {
        Box::pin(async { Err(core::trogonstack::trogonai::host_tools::ToolError::Denied) })
    }

    /// Whether this host commits a staged file change on `approver`'s say-so.
    ///
    /// A host that wants every change put to a person refuses the reviewer's
    /// and a rule's approvals here; the guest is told and the change is not made.
    fn accepts_mutation_approval(&self, _approver: &trogonai_harness_contracts::MutationApprover) -> bool {
        true
    }

    /// Requires declared file mutations to use retained preflight resources.
    /// Hosts with a separate mutation admission boundary may serve those tools directly.
    fn requires_mutation_resource(&self, _name: &str) -> bool {
        true
    }

    /// Executes a host tool.
    fn call_tool(
        &self,
        _request: core::trogonstack::trogonai::host_tools::ToolCall,
    ) -> Result<core::trogonstack::trogonai::host_tools::ToolResult, core::trogonstack::trogonai::host_tools::ToolError>
    {
        Err(core::trogonstack::trogonai::host_tools::ToolError::Denied)
    }

    /// Executes a tool while retaining the host-minted call lifetime.
    fn call_tool_admitted(
        &self,
        request: core::trogonstack::trogonai::host_tools::ToolCall,
        _context: HostToolCallContext,
    ) -> BoxFuture<
        '_,
        Result<core::trogonstack::trogonai::host_tools::ToolResult, core::trogonstack::trogonai::host_tools::ToolError>,
    > {
        Box::pin(async move { self.call_tool(request) })
    }

    /// Returns host workspace information.
    fn workspace_info(
        &self,
    ) -> Result<
        Option<core::trogonstack::trogonai::workspace::WorkspaceInfo>,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    > {
        Ok(None)
    }

    /// Executes a workspace command.
    fn execute(
        &self,
        _command: String,
        _timeout_ms: u32,
    ) -> Result<
        core::trogonstack::trogonai::workspace::CommandResult,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    > {
        Err(core::trogonstack::trogonai::workspace::WorkspaceError::Denied)
    }

    /// What the repository's git config would make a workspace command run.
    ///
    /// The default cannot say.
    fn git_programs(
        &self,
        _command: String,
    ) -> BoxFuture<
        '_,
        Result<
            core::trogonstack::trogonai::workspace::RepositoryGitPrograms,
            core::trogonstack::trogonai::workspace::WorkspaceError,
        >,
    > {
        Box::pin(async { Err(core::trogonstack::trogonai::workspace::WorkspaceError::Unavailable) })
    }

    /// Authorizes access to prompt history.
    fn history_access(&self) -> Result<(), core::trogonstack::trogonai::prompt_history::HistoryError> {
        Err(core::trogonstack::trogonai::prompt_history::HistoryError::Unavailable)
    }

    /// Authorizes access to the result store.
    fn result_store_access(&self) -> Result<(), core::trogonstack::trogonai::result_store::ResultStoreError> {
        Err(core::trogonstack::trogonai::result_store::ResultStoreError::Unavailable)
    }

    /// Opens a URL.
    fn open_url(&self, _url: String) -> core::trogonstack::trogonai::url_opener::OpenOutcome {
        core::trogonstack::trogonai::url_opener::OpenOutcome::Denied
    }

    /// Terminal controls for the supplied standard streams, when granted.
    fn terminal(&self) -> Option<&dyn NativeTerminalCapability> {
        None
    }

    /// Returns terminal dimensions.
    fn terminal_size(
        &self,
    ) -> Result<
        core::trogonstack::trogonai::types::TerminalSize,
        terminal::trogonstack::trogonai::terminal_host::TerminalError,
    > {
        self.terminal()
            .ok_or(terminal::trogonstack::trogonai::terminal_host::TerminalError::Unavailable)?
            .size()
    }

    /// Polls terminal input.
    fn poll_terminal_input(
        &self,
        timeout_ms: Option<u32>,
    ) -> Result<
        terminal::trogonstack::trogonai::terminal_host::InputReadiness,
        terminal::trogonstack::trogonai::terminal_host::TerminalError,
    > {
        self.terminal()
            .ok_or(terminal::trogonstack::trogonai::terminal_host::TerminalError::Unavailable)?
            .poll_input(timeout_ms)
    }

    /// Changes the terminal title.
    fn set_terminal_title(
        &self,
        title: String,
    ) -> Result<(), terminal::trogonstack::trogonai::terminal_host::TerminalError> {
        self.terminal()
            .ok_or(terminal::trogonstack::trogonai::terminal_host::TerminalError::Unavailable)?
            .set_title(title)
    }

    /// Changes terminal raw mode.
    fn set_terminal_raw_mode(
        &self,
        enabled: bool,
    ) -> Result<(), terminal::trogonstack::trogonai::terminal_host::TerminalError> {
        self.terminal()
            .ok_or(terminal::trogonstack::trogonai::terminal_host::TerminalError::Unavailable)?
            .set_raw_mode(enabled)
    }

    /// Queries the cursor through the host probe.
    ///
    /// The default denies the probe. A host that implements it consumes the
    /// terminal's control reply before returning the cell.
    fn cursor_position(
        &self,
    ) -> Result<
        terminal::trogonstack::trogonai::terminal_host::Cursor,
        terminal::trogonstack::trogonai::terminal_host::TerminalError,
    > {
        self.terminal()
            .ok_or(terminal::trogonstack::trogonai::terminal_host::TerminalError::Unavailable)?
            .cursor_position()
    }

    /// Queries the background color through the host probe.
    ///
    /// The default denies the probe. A host that implements it consumes the
    /// terminal's control reply before returning the color.
    fn query_background(
        &self,
    ) -> Result<
        terminal::trogonstack::trogonai::terminal_host::Background,
        terminal::trogonstack::trogonai::terminal_host::TerminalError,
    > {
        self.terminal()
            .ok_or(terminal::trogonstack::trogonai::terminal_host::TerminalError::Unavailable)?
            .query_background()
    }
}

/// Executes workspace commands explicitly enabled for a native component.
pub trait NativeWorkspaceExecutor: Send + Sync + 'static {
    /// Returns workspace information for the same execution boundary.
    fn workspace_info(
        &self,
    ) -> Result<
        Option<core::trogonstack::trogonai::workspace::WorkspaceInfo>,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    >;

    /// Executes one command under host-defined workspace restrictions.
    fn execute(
        &self,
        command: String,
        timeout_ms: u32,
    ) -> Result<
        core::trogonstack::trogonai::workspace::CommandResult,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    >;

    /// Executes under the lifetime of an admitted host-tool invocation.
    fn execute_admitted(
        &self,
        request: WorkspaceProcessRequest,
    ) -> BoxFuture<
        '_,
        Result<
            core::trogonstack::trogonai::workspace::CommandResult,
            core::trogonstack::trogonai::workspace::WorkspaceError,
        >,
    > {
        Box::pin(async move {
            let timeout_ms = u32::try_from(request.timeout.as_millis())
                .map_err(|_| core::trogonstack::trogonai::workspace::WorkspaceError::InvalidInput)?;
            self.execute(request.command, timeout_ms)
        })
    }

    /// What the repository's git config would make `command` run, were it
    /// run here: read from the directory [`Self::workspace_info`] names as
    /// where commands run.
    fn git_programs(
        &self,
        command: String,
    ) -> BoxFuture<
        '_,
        Result<
            core::trogonstack::trogonai::workspace::RepositoryGitPrograms,
            core::trogonstack::trogonai::workspace::WorkspaceError,
        >,
    > {
        Box::pin(workspace_git_programs::in_workspace(self.workspace_info(), command))
    }
}

/// Opens URLs explicitly enabled for a native component.
pub trait NativeUrlOpener: Send + Sync + 'static {
    /// Opens one URL and reports the host outcome.
    fn open(&self, url: String) -> core::trogonstack::trogonai::url_opener::OpenOutcome;
}

/// Native terminal operations required by the terminal component.
pub trait NativeTerminalCapability: Send + Sync + 'static {
    /// Returns terminal dimensions.
    fn size(
        &self,
    ) -> Result<
        core::trogonstack::trogonai::types::TerminalSize,
        terminal::trogonstack::trogonai::terminal_host::TerminalError,
    >;

    /// Polls native standard input.
    fn poll_input(
        &self,
        timeout_ms: Option<u32>,
    ) -> Result<
        terminal::trogonstack::trogonai::terminal_host::InputReadiness,
        terminal::trogonstack::trogonai::terminal_host::TerminalError,
    >;

    /// Sets the native terminal title.
    fn set_title(&self, title: String) -> Result<(), terminal::trogonstack::trogonai::terminal_host::TerminalError>;

    /// Enters or leaves native raw mode.
    fn set_raw_mode(&self, enabled: bool) -> Result<(), terminal::trogonstack::trogonai::terminal_host::TerminalError>;

    /// Queries the cursor and consumes the terminal's control reply.
    fn cursor_position(
        &self,
    ) -> Result<
        terminal::trogonstack::trogonai::terminal_host::Cursor,
        terminal::trogonstack::trogonai::terminal_host::TerminalError,
    >;

    /// Queries the background color and consumes the terminal's control reply.
    fn query_background(
        &self,
    ) -> Result<
        terminal::trogonstack::trogonai::terminal_host::Background,
        terminal::trogonstack::trogonai::terminal_host::TerminalError,
    >;
}

/// Optional native capabilities. Storage is configured separately and always granted.
#[derive(Default)]
pub struct NativeCapabilityOptions {
    clipboard: Option<Arc<dyn trogonai_harness_host::Clipboard>>,
    workspace_info: Option<core::trogonstack::trogonai::workspace::WorkspaceInfo>,
    workspace_executor: Option<Arc<dyn NativeWorkspaceExecutor>>,
    tool_roles: Option<Arc<native_tool_roles::NativeToolRoles>>,
    url_opener: Option<Arc<dyn NativeUrlOpener>>,
    terminal: Option<Arc<dyn NativeTerminalCapability>>,
}

impl NativeCapabilityOptions {
    /// Allows text writes through an injected native clipboard.
    #[must_use]
    pub fn with_clipboard(mut self, clipboard: Arc<dyn trogonai_harness_host::Clipboard>) -> Self {
        self.clipboard = Some(clipboard);
        self
    }

    /// Advertises the native workspace root without enabling command execution.
    #[must_use]
    pub fn with_workspace_info(mut self, info: core::trogonstack::trogonai::workspace::WorkspaceInfo) -> Self {
        self.workspace_info = Some(info);
        self
    }

    /// Allows workspace execution through the supplied restricted executor.
    ///
    /// Execution is its own grant: it advertises no file tools. The file tools
    /// are tool components, given with [`Self::with_tool_roles`].
    #[must_use]
    pub fn with_workspace_executor(mut self, executor: Arc<dyn NativeWorkspaceExecutor>) -> Self {
        self.workspace_executor = Some(executor);
        self
    }

    /// Advertises the tools of loaded tool-role components beside the native
    /// ones. Call [`Self::check_tool_roles`] once every other tool grant is set.
    #[must_use]
    pub fn with_tool_roles(mut self, roles: Arc<native_tool_roles::NativeToolRoles>) -> Self {
        self.tool_roles = Some(roles);
        self
    }

    /// Refuses a role tool whose name a native host tool already advertises.
    pub fn check_tool_roles(&self) -> anyhow::Result<()> {
        let Some(roles) = &self.tool_roles else {
            return Ok(());
        };
        let native = self.native_tool_definitions();
        for name in roles.names() {
            if native.iter().any(|tool| tool.name == name.as_str()) {
                anyhow::bail!("tool component tool `{name}` collides with a native host tool");
            }
        }
        Ok(())
    }

    /// Whether a tool component given here was admitted to run commands in the workspace.
    fn tool_components_run_commands(&self) -> bool {
        self.tool_roles
            .as_ref()
            .is_some_and(|roles| roles.run_workspace_commands())
    }

    fn native_tool_definitions(&self) -> Vec<core::trogonstack::trogonai::host_tools::Definition> {
        let mut tools = Vec::new();
        if self.workspace_executor.is_some() {
            tools.push(native_host_tools::workspace_tool());
        }
        tools
    }

    /// Allows URL opening through the supplied native opener.
    #[must_use]
    pub fn with_url_opener(mut self, opener: Arc<dyn NativeUrlOpener>) -> Self {
        self.url_opener = Some(opener);
        self
    }

    /// Installs the native terminal operations required by the terminal world.
    #[must_use]
    pub fn with_terminal(mut self, terminal: Arc<dyn NativeTerminalCapability>) -> Self {
        self.terminal = Some(terminal);
        self
    }

    fn available_capabilities(&self) -> Vec<Capability> {
        let mut available = Vec::new();
        if self.clipboard.is_some() {
            available.extend([Capability::ClipboardRead, Capability::ClipboardWrite]);
        }
        if self.workspace_info.is_some() || self.workspace_executor.is_some() {
            available.push(Capability::WorkspaceInfo);
        }
        if self.workspace_executor.is_some() {
            available.extend([
                Capability::WorkspaceExecute,
                Capability::ToolCatalog,
                Capability::ToolCall,
            ]);
        }
        if self.tool_roles.as_ref().is_some_and(|r| !r.is_empty()) {
            available.extend([Capability::ToolCatalog, Capability::ToolCall]);
        }
        if self.url_opener.is_some() {
            available.push(Capability::UrlOpen);
        }
        if self.terminal.is_some() {
            available.push(Capability::Terminal);
        }
        available
    }
}

/// Production policy granting native stores while retaining explicit capability gates.
pub struct NativeHostPolicy {
    capabilities: NativeCapabilityOptions,
}

impl NativeHostPolicy {
    /// Builds a native policy with the supplied optional capabilities.
    #[must_use]
    pub const fn new(capabilities: NativeCapabilityOptions) -> Self {
        Self { capabilities }
    }
}

impl Default for NativeHostPolicy {
    fn default() -> Self {
        Self::new(NativeCapabilityOptions::default())
    }
}

impl NativeHostPolicy {
    /// A role tool is served only under a name no native host tool advertises.
    fn serves_role_tool(&self, name: &str) -> bool {
        self.capabilities
            .tool_roles
            .as_ref()
            .is_some_and(|roles| roles.serves(name))
            && !self
                .capabilities
                .native_tool_definitions()
                .iter()
                .any(|tool| tool.name == name)
    }
}

impl HostPolicy for NativeHostPolicy {
    fn config_access(&self) -> Result<(), core::trogonstack::trogonai::config_store::ConfigError> {
        Ok(())
    }

    fn session_access(&self) -> Result<(), core::trogonstack::trogonai::session_store::SessionError> {
        Ok(())
    }

    fn oauth_access(&self) -> Result<(), oauth_storage::trogonstack::trogonai::oauth_store::OauthStoreError> {
        Ok(())
    }

    fn clipboard_access(&self) -> Result<(), core::trogonstack::trogonai::clipboard::ClipboardError> {
        if self.capabilities.clipboard.is_some() {
            Ok(())
        } else {
            Err(core::trogonstack::trogonai::clipboard::ClipboardError::Denied)
        }
    }

    fn clipboard_read(
        &self,
        _current: Option<&str>,
    ) -> Result<Option<String>, core::trogonstack::trogonai::clipboard::ClipboardError> {
        if self.capabilities.clipboard.is_some() {
            Err(core::trogonstack::trogonai::clipboard::ClipboardError::Unavailable)
        } else {
            Err(core::trogonstack::trogonai::clipboard::ClipboardError::Denied)
        }
    }

    fn clipboard_write(
        &self,
        text: String,
    ) -> Result<Option<String>, core::trogonstack::trogonai::clipboard::ClipboardError> {
        let clipboard = self
            .capabilities
            .clipboard
            .as_ref()
            .ok_or(core::trogonstack::trogonai::clipboard::ClipboardError::Denied)?;
        futures_executor::block_on(clipboard.copy(&text))
            .map_err(|error| match error {
                trogonai_harness_host::ClipboardError::Unsupported => {
                    core::trogonstack::trogonai::clipboard::ClipboardError::Unavailable
                }
                trogonai_harness_host::ClipboardError::Failed => {
                    core::trogonstack::trogonai::clipboard::ClipboardError::Failed
                }
            })
            .map(|()| None)
    }

    fn list_tools(
        &self,
    ) -> Result<
        Vec<core::trogonstack::trogonai::host_tools::Definition>,
        core::trogonstack::trogonai::host_tools::ToolError,
    > {
        let mut tools = self.capabilities.native_tool_definitions();
        if let Some(roles) = &self.capabilities.tool_roles {
            let native: Vec<String> = tools.iter().map(|tool| tool.name.clone()).collect();
            // The embed contract asks before every host tool runs, and the core
            // refuses a list in which any tool says otherwise, dropping every
            // tool with it. Whether a role may skip approval is the host's
            // decision, not the role's, so a role that claims it needs none is
            // offered as needing it, like every other host tool here.
            tools.extend(
                roles
                    .definitions()
                    .into_iter()
                    .filter(|tool| !native.contains(&tool.name))
                    .map(|tool| core::trogonstack::trogonai::host_tools::Definition {
                        requires_approval: true,
                        ..tool
                    }),
            );
        }
        Ok(tools)
    }

    fn component_mutation_workspace(
        &self,
        request: &core::trogonstack::trogonai::host_tools::ToolCall,
    ) -> Result<host_mutations::MutationWorkspace, core::trogonstack::trogonai::host_tools::ToolError> {
        if !self.serves_role_tool(&request.name) {
            return Err(core::trogonstack::trogonai::host_tools::ToolError::Denied);
        }
        self.capabilities
            .tool_roles
            .as_ref()
            .ok_or(core::trogonstack::trogonai::host_tools::ToolError::Denied)?
            .mutation_workspace(&request.name)
    }

    fn call_staged_component_mutation(
        &self,
        request: core::trogonstack::trogonai::host_tools::ToolCall,
        context: HostToolCallContext,
        approval: Arc<host_mutations::ComponentMutationApproval>,
    ) -> BoxFuture<
        '_,
        Result<core::trogonstack::trogonai::host_tools::ToolResult, core::trogonstack::trogonai::host_tools::ToolError>,
    > {
        Box::pin(async move {
            if !self.serves_role_tool(&request.name) {
                return Err(core::trogonstack::trogonai::host_tools::ToolError::Denied);
            }
            self.capabilities
                .tool_roles
                .as_ref()
                .ok_or(core::trogonstack::trogonai::host_tools::ToolError::Denied)?
                .call_staged_mutation(request, context, approval)
                .await
        })
    }

    fn requires_mutation_resource(&self, name: &str) -> bool {
        !self.serves_role_tool(name)
    }

    fn call_tool(
        &self,
        request: core::trogonstack::trogonai::host_tools::ToolCall,
    ) -> Result<core::trogonstack::trogonai::host_tools::ToolResult, core::trogonstack::trogonai::host_tools::ToolError>
    {
        // A tool component serves its tools only through an admitted
        // invocation; anything else is not a tool this host was granted. The
        // host itself reads and writes no workspace file.
        if self.serves_role_tool(&request.name) {
            return Err(core::trogonstack::trogonai::host_tools::ToolError::Unavailable);
        }
        Err(core::trogonstack::trogonai::host_tools::ToolError::Denied)
    }

    fn call_tool_admitted(
        &self,
        request: core::trogonstack::trogonai::host_tools::ToolCall,
        context: HostToolCallContext,
    ) -> BoxFuture<
        '_,
        Result<core::trogonstack::trogonai::host_tools::ToolResult, core::trogonstack::trogonai::host_tools::ToolError>,
    > {
        if self.serves_role_tool(&request.name) {
            return Box::pin(async move {
                let roles = self
                    .capabilities
                    .tool_roles
                    .as_ref()
                    .ok_or(core::trogonstack::trogonai::host_tools::ToolError::Denied)?;
                roles.call(request, context).await
            });
        }
        if request.name != native_host_tools::WORKSPACE_EXECUTE {
            return Box::pin(async move { self.call_tool(request) });
        }
        Box::pin(async move {
            let executor = self
                .capabilities
                .workspace_executor
                .as_ref()
                .ok_or(core::trogonstack::trogonai::host_tools::ToolError::Denied)?;
            let (command, timeout) = parse_workspace_tool_input(&request.input_json)?;
            let result = executor
                .execute_admitted(WorkspaceProcessRequest {
                    command,
                    timeout,
                    deadline: context.deadline,
                    cancel: context.cancel,
                    max_result_bytes: context.max_result_bytes,
                })
                .await
                .map_err(workspace_tool_error)?;
            let text = format_workspace_tool_result(&result, context.max_result_bytes)?;
            Ok(native_host_tools::text_result(request.id, text, false))
        })
    }

    fn workspace_info(
        &self,
    ) -> Result<
        Option<core::trogonstack::trogonai::workspace::WorkspaceInfo>,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    > {
        if let Some(info) = &self.capabilities.workspace_info {
            return Ok(Some(info.clone()));
        }
        self.capabilities
            .workspace_executor
            .as_ref()
            .map_or(Ok(None), |executor| executor.workspace_info())
    }

    fn execute(
        &self,
        command: String,
        timeout_ms: u32,
    ) -> Result<
        core::trogonstack::trogonai::workspace::CommandResult,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    > {
        self.capabilities
            .workspace_executor
            .as_ref()
            .ok_or(core::trogonstack::trogonai::workspace::WorkspaceError::Denied)?
            .execute(command, timeout_ms)
    }

    fn git_programs(
        &self,
        command: String,
    ) -> BoxFuture<
        '_,
        Result<
            core::trogonstack::trogonai::workspace::RepositoryGitPrograms,
            core::trogonstack::trogonai::workspace::WorkspaceError,
        >,
    > {
        match self.capabilities.workspace_executor.as_ref() {
            Some(executor) => executor.git_programs(command),
            // A tool component, such as the process tool, runs the workspace's commands
            // where the host says they run.
            None if self.capabilities.tool_components_run_commands() => {
                Box::pin(workspace_git_programs::in_workspace(self.workspace_info(), command))
            }
            None => Box::pin(async { Err(core::trogonstack::trogonai::workspace::WorkspaceError::Denied) }),
        }
    }

    fn history_access(&self) -> Result<(), core::trogonstack::trogonai::prompt_history::HistoryError> {
        Ok(())
    }

    fn result_store_access(&self) -> Result<(), core::trogonstack::trogonai::result_store::ResultStoreError> {
        Ok(())
    }

    fn open_url(&self, url: String) -> core::trogonstack::trogonai::url_opener::OpenOutcome {
        self.capabilities
            .url_opener
            .as_ref()
            .map_or(core::trogonstack::trogonai::url_opener::OpenOutcome::Denied, |opener| {
                opener.open(url)
            })
    }

    fn terminal(&self) -> Option<&dyn NativeTerminalCapability> {
        self.capabilities.terminal.as_deref()
    }
}

fn parse_workspace_tool_input(
    input_json: &str,
) -> Result<(String, Duration), core::trogonstack::trogonai::host_tools::ToolError> {
    let value: serde_json::Value = serde_json::from_str(input_json)
        .map_err(|_| core::trogonstack::trogonai::host_tools::ToolError::InvalidRequest)?;
    let command = value
        .get("command")
        .and_then(serde_json::Value::as_str)
        .filter(|command| !command.is_empty())
        .ok_or(core::trogonstack::trogonai::host_tools::ToolError::InvalidRequest)?;
    let timeout_ms = value.get("timeoutMs").map_or(Ok(30_000_u64), |timeout| {
        timeout
            .as_u64()
            .filter(|value| u32::try_from(*value).is_ok())
            .ok_or(core::trogonstack::trogonai::host_tools::ToolError::InvalidRequest)
    })?;
    Ok((command.to_owned(), Duration::from_millis(timeout_ms)))
}

fn workspace_tool_error(
    error: core::trogonstack::trogonai::workspace::WorkspaceError,
) -> core::trogonstack::trogonai::host_tools::ToolError {
    match error {
        WorkspaceError::Unavailable => ToolError::Unavailable,
        WorkspaceError::InvalidContract | WorkspaceError::InvalidInput => ToolError::InvalidRequest,
        WorkspaceError::Denied => ToolError::Denied,
        WorkspaceError::Cancelled => ToolError::Cancelled,
        WorkspaceError::Deadline => ToolError::Deadline,
        WorkspaceError::TooLarge | WorkspaceError::Failed => ToolError::Failed,
    }
}

fn format_workspace_tool_result(
    result: &core::trogonstack::trogonai::workspace::CommandResult,
    max_result_bytes: u64,
) -> Result<String, core::trogonstack::trogonai::host_tools::ToolError> {
    let mut output = String::new();
    output.push_str(&String::from_utf8_lossy(&result.stdout.bytes));
    if !result.stderr.bytes.is_empty() {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&String::from_utf8_lossy(&result.stderr.bytes));
    }
    if result.stdout.truncated || result.stderr.truncated {
        output.push_str(&format!(
            "\n[output truncated: stdout {}/{} bytes, stderr {}/{} bytes]",
            result.stdout.bytes.len(),
            result.stdout.total_bytes,
            result.stderr.bytes.len(),
            result.stderr.total_bytes
        ));
    }
    output.push_str(&format!("\n[exit code: {}]", result.exit_code));

    let cap =
        usize::try_from(max_result_bytes).map_err(|_| core::trogonstack::trogonai::host_tools::ToolError::Failed)?;
    if output.len() <= cap {
        return Ok(output);
    }
    const NOTICE: &str = "\n[workspace command output truncated: result budget]";
    let room = cap.saturating_sub(NOTICE.len());
    output.truncate(trogonai_harness_text::boundary::backward_boundary(&output, room));
    if NOTICE.len() <= cap {
        output.push_str(NOTICE);
    }
    Ok(output)
}

/// Live host service ownership, separate from Wasm tables and replay history.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ServiceResourceSnapshot {
    /// Open instruction turns.
    pub context_turns: usize,
    /// Frozen instruction selections.
    pub context_selections: usize,
    /// Open artifact scopes.
    pub artifact_scopes: usize,
    /// Open artifact handles.
    pub artifact_handles: usize,
    /// Retained artifact payloads, including intentionally retained session data.
    pub artifact_records: usize,
    /// Sum of retained artifact payload bytes.
    pub artifact_bytes: usize,
    /// Open MCP brokers.
    pub mcp_brokers: usize,
    /// Retained MCP selections.
    pub mcp_selected: usize,
    /// Retained MCP input continuations.
    pub mcp_pending: usize,
}

impl HostState {
    /// Observes exact current host service ownership without changing admission.
    ///
    /// # Errors
    /// Returns an error if a service ownership mutex is poisoned.
    pub fn service_resource_snapshot(&self) -> anyhow::Result<ServiceResourceSnapshot> {
        let (context_turns, context_selections) = self.context.live_resources()?;
        let (artifact_scopes, artifact_handles, artifact_records, artifact_bytes) = self.artifacts.live_resources()?;
        Ok(ServiceResourceSnapshot {
            context_turns,
            context_selections,
            artifact_scopes,
            artifact_handles,
            artifact_records,
            artifact_bytes,
            mcp_brokers: self.mcp_resources.brokers.len(),
            mcp_selected: self.mcp_resources.selected.len(),
            mcp_pending: self.mcp_resources.pending.len(),
        })
    }

    /// Creates default-denied state with no inherited process capabilities.
    #[must_use]
    pub fn denied() -> Self {
        Self::with_policy(DeniedPolicy)
    }

    /// Creates default-denied state whose guest reads and writes the standard
    /// streams in `wasi`.
    ///
    /// Standard streams are not a capability grant: the `core` world's ACP
    /// service and the `terminal` world's surface are carried on them, so a
    /// guest given none reads end-of-input at once and exits without having
    /// served anything. Every other capability stays denied.
    #[must_use]
    pub fn denied_with_wasi(wasi: WasiCtx) -> Self {
        Self::with_wasi(DeniedPolicy, HostStores::in_memory(), wasi)
    }

    /// Grants terminal controls and a fresh session store for the lifetime of this host.
    #[must_use]
    pub fn isolated_terminal(wasi: WasiCtx, terminal: Arc<dyn NativeTerminalCapability>) -> Self {
        Self::with_wasi(IsolatedTerminalPolicy(terminal), HostStores::in_memory(), wasi)
            .with_available_capabilities([Capability::SessionStore, Capability::Terminal])
    }

    /// Creates isolated state with all in-memory stores enabled.
    #[must_use]
    pub fn in_memory() -> Self {
        Self::with_policy(InMemoryPolicy).with_available_capabilities([
            Capability::ConfigStore,
            Capability::PromptHistory,
            Capability::SessionStore,
            Capability::OauthStore,
            Capability::ResultStore,
            Capability::WorkspaceInfo,
            Capability::ClipboardRead,
            Capability::ClipboardWrite,
        ])
    }

    /// Creates isolated in-memory-policy state with injected independent stores.
    #[must_use]
    pub fn with_in_memory_stores(stores: HostStores) -> Self {
        Self::with_stores(InMemoryPolicy, stores)
    }

    /// Creates isolated in-memory state whose guest reads and writes the
    /// standard streams in `wasi` rather than none at all.
    #[must_use]
    pub fn in_memory_with_wasi(wasi: WasiCtx) -> Self {
        Self::with_wasi(InMemoryPolicy, HostStores::in_memory(), wasi)
    }

    /// Creates isolated in-memory state with an injected capability policy.
    #[must_use]
    pub fn with_policy(policy: impl HostPolicy) -> Self {
        Self::with_stores(policy, HostStores::in_memory())
    }

    /// Creates isolated state with injected capability policy and independent stores.
    #[must_use]
    pub fn with_stores(policy: impl HostPolicy, stores: HostStores) -> Self {
        Self::with_wasi(policy, stores, WasiCtx::builder().build())
    }

    /// Creates production native state with inherited process standard streams.
    #[must_use]
    pub fn native(stores: HostStores, capabilities: NativeCapabilityOptions) -> Self {
        let wasi = WasiCtx::builder().inherit_stdio().build();
        Self::native_with_wasi(stores, capabilities, wasi)
    }

    /// Creates native state with caller-supplied standard streams.
    #[must_use]
    pub fn native_with_wasi(stores: HostStores, capabilities: NativeCapabilityOptions, wasi: WasiCtx) -> Self {
        let available = capabilities.available_capabilities();
        Self::with_wasi(NativeHostPolicy::new(capabilities), stores, wasi).with_available_capabilities(available)
    }

    /// WIT `session-store.load` through this host's policy and session slot.
    pub async fn session_load(
        &self,
        id: String,
    ) -> Result<
        Option<core::trogonstack::trogonai::types::VersionedBytes>,
        core::trogonstack::trogonai::session_store::SessionError,
    > {
        self.policy.session_access()?;
        if self.stores.sessions.requires_root_admission() && self.store_scope.authority.root().is_none() {
            return Err(core::trogonstack::trogonai::session_store::SessionError::NotFound);
        }
        self.stores.sessions.session_load(&self.store_scope, id).await
    }

    /// WIT `session-store.commit` through this host's policy and session slot.
    pub async fn session_commit(
        &self,
        id: String,
        value: Vec<u8>,
        expected_revision: Option<Vec<u8>>,
    ) -> Result<Vec<u8>, core::trogonstack::trogonai::session_store::SessionError> {
        self.policy.session_access()?;
        let fresh_root = self.stores.sessions.requires_root_admission()
            && expected_revision.is_none()
            && self.store_scope.authority.root().is_none();
        if self.stores.sessions.requires_root_admission() && self.store_scope.authority.root().is_none() && !fresh_root
        {
            return Err(core::trogonstack::trogonai::session_store::SessionError::NotFound);
        }
        let root = trogonai_harness_types::SessionId::new(&id)
            .map_err(|_| core::trogonstack::trogonai::session_store::SessionError::InvalidRecord)?;
        let result = self
            .stores
            .sessions
            .session_commit(&self.store_scope, id, value, expected_revision)
            .await;
        if result.is_ok() && fresh_root {
            self.admit_session_root(root)
                .map_err(|_| core::trogonstack::trogonai::session_store::SessionError::Failed)?;
        }
        result
    }

    /// WIT `oauth-store.load` through this host's policy and oauth slot.
    pub async fn oauth_load(
        &self,
        provider: String,
    ) -> Result<
        Option<core::trogonstack::trogonai::types::VersionedBytes>,
        oauth_storage::trogonstack::trogonai::oauth_store::OauthStoreError,
    > {
        self.policy.oauth_access()?;
        self.stores.oauth.oauth_load(&self.store_scope, provider).await
    }

    /// WIT `oauth-store.commit` through this host's policy and oauth slot.
    pub async fn oauth_commit(
        &self,
        provider: String,
        value: Vec<u8>,
        expected_revision: Option<Vec<u8>>,
    ) -> Result<Vec<u8>, oauth_storage::trogonstack::trogonai::oauth_store::OauthStoreError> {
        self.policy.oauth_access()?;
        self.stores
            .oauth
            .oauth_commit(&self.store_scope, provider, value, expected_revision)
            .await
    }

    /// WIT `prompt-history.append` through this host's policy and history slot.
    pub async fn history_append(
        &self,
        timestamp_ms: i64,
        workspace_root: String,
        text: Vec<u8>,
    ) -> Result<
        core::trogonstack::trogonai::prompt_history::AppendOutcome,
        core::trogonstack::trogonai::prompt_history::HistoryError,
    > {
        self.policy.history_access()?;
        self.stores
            .history
            .history_append(&self.store_scope, timestamp_ms, workspace_root, text)
            .await
    }

    /// WIT `config-store.get` through this host's policy and config slot.
    pub async fn config_get(
        &self,
        id: String,
    ) -> Result<Option<Vec<u8>>, core::trogonstack::trogonai::config_store::ConfigError> {
        self.policy.config_access()?;
        self.stores.config.config_get(&self.store_scope, id).await
    }

    /// WIT `config-store.set` through this host's policy and config slot.
    pub async fn config_set(
        &self,
        id: String,
        value: Vec<u8>,
    ) -> Result<(), core::trogonstack::trogonai::config_store::ConfigError> {
        self.policy.config_access()?;
        self.stores.config.config_set(&self.store_scope, id, value).await
    }

    /// WIT `result-store.put` through this host's policy and result slot.
    pub async fn result_put(
        &self,
        value: core::trogonstack::trogonai::host_tools::ToolResult,
    ) -> Result<
        core::trogonstack::trogonai::host_tools::SpillReference,
        core::trogonstack::trogonai::result_store::ResultStoreError,
    > {
        self.policy.result_store_access()?;
        self.stores.results.result_put(&self.store_scope, value).await
    }

    /// WIT `result-store.read` through this host's policy and result slot.
    pub async fn result_read(
        &self,
        id: String,
        offset: u64,
        max_bytes: u32,
    ) -> Result<Vec<u8>, core::trogonstack::trogonai::result_store::ResultStoreError> {
        self.policy.result_store_access()?;
        self.stores
            .results
            .result_read(&self.store_scope, id, offset, max_bytes)
            .await
    }

    /// WIT `clipboard.write` through this host's policy.
    pub fn clipboard_write(
        &mut self,
        text: String,
    ) -> Result<(), core::trogonstack::trogonai::clipboard::ClipboardError> {
        self.clipboard = self.policy.clipboard_write(text)?;
        Ok(())
    }

    /// WIT `url-opener.open` through this host's policy.
    pub fn open_url(&self, url: String) -> core::trogonstack::trogonai::url_opener::OpenOutcome {
        self.policy.open_url(url)
    }

    /// WIT `workspace.execute` through this host's policy.
    pub fn workspace_execute(
        &self,
        command: String,
        timeout_ms: u32,
    ) -> Result<
        core::trogonstack::trogonai::workspace::CommandResult,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    > {
        self.policy.execute(command, timeout_ms)
    }

    /// WIT `host-tools.call` through this host's policy.
    pub fn call_host_tool(
        &self,
        request: core::trogonstack::trogonai::host_tools::ToolCall,
    ) -> BoxFuture<
        'static,
        Result<core::trogonstack::trogonai::host_tools::ToolResult, core::trogonstack::trogonai::host_tools::ToolError>,
    > {
        if request.cancelled {
            return Box::pin(async { Err(core::trogonstack::trogonai::host_tools::ToolError::Cancelled) });
        }
        if u64::try_from(request.input_json.len()).ok() != Some(request.input_byte_length) {
            return Box::pin(async { Err(core::trogonstack::trogonai::host_tools::ToolError::InvalidRequest) });
        }
        if !request.metadata.is_empty() || trogonai_harness_types::ToolName::new(request.name.clone()).is_err() {
            return Box::pin(async { Err(core::trogonstack::trogonai::host_tools::ToolError::InvalidRequest) });
        }
        // A file change is staged, approved and committed through host-mutations;
        // calling the tool directly would make it with no approval at all.
        if host_mutations::is_file_tool(self.policy.as_ref(), &request.name) {
            return Box::pin(async { Err(core::trogonstack::trogonai::host_tools::ToolError::Denied) });
        }
        if request.replay_policy == core::trogonstack::trogonai_tool::types::HostReplayPolicy::Idempotent
            && !self.policy.list_tools().ok().is_some_and(|tools| {
                tools.into_iter().any(|tool| {
                    tool.name == request.name
                        && tool.execution_policy.is_some_and(|policy| {
                            policy.replay == core::trogonstack::trogonai_tool::types::HostReplayPolicy::Idempotent
                        })
                })
            })
        {
            return Box::pin(async { Err(core::trogonstack::trogonai::host_tools::ToolError::Denied) });
        }
        let invocation = match self.invocations.begin(
            InvocationInput {
                session: request.session_id.clone(),
                turn: request.turn_id,
                call: Some(request.id.clone()),
                workspaces: request.workspace_ids.clone(),
                max_input_bytes: request.input_byte_length,
                max_result_bytes: request.max_result_bytes,
                deadline_after: request.deadline_after_nanos.map(std::time::Duration::from_nanos),
            },
            &self.authority,
            Capability::ToolCall,
        ) {
            Ok(invocation) => invocation,
            Err(error) => return Box::pin(async move { Err(invocation_tool_error(error)) }),
        };
        let deadline = match invocation.remaining_deadline(&self.authority) {
            Ok(deadline) => deadline,
            Err(error) => return Box::pin(async move { Err(invocation_tool_error(error)) }),
        };
        let completion = match self.claimed_tool_completion(&invocation.info().session) {
            Ok(completion) => completion,
            Err(error) => return Box::pin(async move { Err(error) }),
        };
        let policy = Arc::clone(&self.policy);
        let authority = self.authority.clone();
        let expected_call = request.id.clone();
        let max_result_bytes = request.max_result_bytes;
        let context = HostToolCallContext {
            cancel: invocation.cancel_token(),
            deadline,
            max_result_bytes,
        };
        Box::pin(async move {
            let completed = async {
                let result = policy.call_tool_admitted(request, context).await?;
                invocation.ensure_live(&authority).map_err(invocation_tool_error)?;
                if result.call_id != expected_call
                    || validated_tool_result_bytes(&result).is_none_or(|bytes| bytes > max_result_bytes)
                {
                    return Err(core::trogonstack::trogonai::host_tools::ToolError::Failed);
                }
                Ok(result)
            };
            match completion {
                Some(completion) => completion.retain(&invocation, &authority, completed).await?,
                None => completed.await,
            }
        })
    }

    /// WIT `host-tools.list-tools` through this host's policy.
    pub fn list_host_tools(
        &self,
    ) -> Result<
        Vec<core::trogonstack::trogonai::host_tools::Definition>,
        core::trogonstack::trogonai::host_tools::ToolError,
    > {
        self.policy.list_tools()
    }

    /// Installs an explicitly granted HTTP capability, including offline providers.
    #[must_use]
    pub fn with_http_hooks(mut self, hooks: impl WasiHttpHooks + 'static) -> Self {
        self.http_hooks = Box::new(hooks);
        self.make_capability_available(Capability::OutboundHttp);
        self
    }

    fn with_wasi(policy: impl HostPolicy, stores: HostStores, wasi: WasiCtx) -> Self {
        let store_scope = policy
            .workspace_info()
            .ok()
            .flatten()
            .and_then(|info| trogonai_harness_session::layout::WorkspaceRoot::new(&info.root))
            .map_or_else(storage::default_store_scope, StoreScope::isolated);
        Self {
            wasi,
            http: WasiHttpCtx::new(),
            http_hooks: Box::new(DeniedHttp),
            table: ResourceTable::new(),
            policy: Arc::new(policy),
            stores,
            store_scope,
            persistence_resources: Default::default(),
            mutation_resources: Default::default(),
            journal_authority: None,
            durable_journal: durable_journal::JournalBindings::default(),
            artifacts: artifact_service::ArtifactService::default(),
            context: context_service::ContextService::default(),
            provider: None,
            mcp: None,
            mcp_resources: mcp_host::McpResources::default(),
            skills: None,
            script_runs: script_service::ScriptRuns::default(),
            language_runs: language_service::LanguageRuns::default(),
            authority: CapabilityAuthority::new(ComponentProfile::Core),
            invocations: InvocationRegistry::default(),
            granted_capabilities: BTreeSet::new(),
            available_capabilities: BTreeSet::new(),
            clipboard: None,
            telemetry: None,
            lifecycle_hooks: None,
            model_call: None,
            contract_checker: None,
            contract_approver: None,
            contract_binding: None,
            definitions: Arc::new(NoDefinitions),
            limits: ResourceBudget::default().store_limits(),
            interruption: Interruption::default(),
        }
    }

    /// Takes the component's telemetry records into `sink`.
    ///
    /// Without one, the component's `sink.enabled` answers no and it records
    /// nothing. The application owns the sink and so decides what is exported
    /// and where, exactly as it would for an agent running natively.
    #[must_use]
    pub fn with_telemetry_sink(mut self, sink: Arc<dyn trogonai_harness_telemetry::TelemetrySink>) -> Self {
        self.telemetry = Some(sink);
        self
    }

    /// Installs the lifecycle hook components this host selected.
    #[must_use]
    pub fn with_lifecycle_hooks(mut self, hooks: HostLifecycleHooks) -> Self {
        self.lifecycle_hooks = Some(hooks);
        self
    }

    /// Installs the model-call plugin this host selected.
    #[must_use]
    pub fn with_model_call_component(
        mut self,
        component: trogonai_harness_host_native::model_call_component::ModelCallComponent,
    ) -> Self {
        self.model_call = Some(Arc::new(component));
        self
    }

    /// Installs the task-contract checker this host selected.
    #[must_use]
    pub fn with_contract_checker_component(
        mut self,
        component: trogonai_harness_host_native::contract_checker::ContractCheckerComponent,
    ) -> Self {
        self.contract_checker = Some(Arc::new(component));
        self
    }

    /// Installs the task-contract approver this host selected.
    #[must_use]
    pub fn with_contract_approver_component(
        mut self,
        component: trogonai_harness_host_native::contract_approver::ContractApproverComponent,
    ) -> Self {
        self.contract_approver = Some(Arc::new(component));
        self
    }

    /// Serves the guest's agent definition from `source`. Without one the
    /// guest runs with no system prompt and no turn guidance.
    #[must_use]
    pub fn with_definitions(mut self, source: Arc<dyn DefinitionSource>) -> Self {
        self.definitions = source;
        self
    }

    /// Grants one application-selected durable journal to this host.
    #[must_use]
    pub fn with_journal_authority(mut self, authority: guest_journal::JournalAuthority) -> Self {
        self.grant_journal_authority(authority);
        self
    }

    /// Grants a journal after the native application has selected the session.
    pub fn grant_journal_authority(&mut self, authority: guest_journal::JournalAuthority) {
        self.journal_authority = Some(authority);
    }

    /// Sets the total scheduler, reader, lock, startup and writer resource ceiling.
    /// Capacity is reserved before opening native locks and returned on drop/cancel.
    #[must_use]
    pub fn with_persistence_resource_limit(mut self, limit: usize) -> Self {
        self.persistence_resources = persistence_resources::PersistenceResources::new(limit);
        self
    }

    /// Admit the root chosen by the trusted embedding, including before guest resume.
    /// Guest-provided parent strings cannot change this binding.
    pub fn admit_session_root(&self, root: trogonai_harness_types::SessionId) -> Result<(), AdmissionError> {
        self.store_scope.admit_root(root)
    }

    /// Admit a scheduler configuration selected by the trusted host permission boundary.
    pub fn admit_session_configuration(
        &self,
        id: trogonai_harness_types::SessionId,
        configuration: trogonai_harness_subagent::configuration::Configuration,
    ) -> Result<(), AdmissionError> {
        self.store_scope.admit_configuration(id, configuration)
    }

    /// Rebinds storage to host-selected workspace, account, and guest-session authority.
    #[must_use]
    pub fn with_store_scope(mut self, scope: StoreScope) -> Self {
        self.store_scope = scope;
        self.artifacts.reset();
        self
    }

    /// Installs the host-owned project-instruction and transient-context service.
    #[must_use]
    pub fn with_context_service(
        mut self,
        provider: Arc<trogonai_harness_agent::project_context::DefaultContextProvider>,
        workspace_root: std::path::PathBuf,
        workspace: core::trogonstack::trogonai::workspace::WorkspaceInfo,
        host: Arc<trogonai_harness_host::Host>,
        environment: Arc<dyn trogonai_harness_host::Environment>,
    ) -> Self {
        self.context = context_service::ContextService::active(provider, workspace_root, workspace, host, environment);
        self.make_capability_available(Capability::WorkspaceContext);
        self.make_capability_available(Capability::Instructions);
        self
    }

    /// Installs the credential-owning provider required by the core component.
    #[must_use]
    pub fn with_provider_service(mut self, provider: Arc<host_provider_service::HostProviderService>) -> Self {
        self.provider = Some(provider);
        self
    }

    /// Installs a configured, host-owned MCP broker for this guest session.
    #[must_use]
    pub fn with_mcp_broker(mut self, broker: mcp_broker::McpBrokerHandle) -> Self {
        self.mcp = Some(broker);
        self.make_capability_available(Capability::McpClient);
        self
    }

    /// Installs an explicit, bounded, immutable host-supplied skill catalog
    /// for the opt-in `skills-embed` world.
    ///
    /// Installing a catalog alone does not grant skills on ordinary `Core`,
    /// `Embed`, `Terminal`, `Tool`, or `Provider` profiles; the host must
    /// activate [`ComponentProfile::SkillsEmbed`] (for example through
    /// [`instantiate_skills_embed`] or [`HostState::activate_skills_embed`]).
    #[must_use]
    pub fn with_skills(mut self, catalog: trogonai_harness_skills::SkillCatalog) -> Self {
        self.skills = Some(catalog);
        self.make_capability_available(Capability::SkillService);
        self
    }

    /// Activates [`ComponentProfile::SkillsEmbed`] on this host state so
    /// [`Capability::SkillService`] is declared and governed by the live
    /// [`CapabilityAuthority`] epoch.
    pub fn activate_skills_embed(&mut self) {
        self.activate_profile(ComponentProfile::SkillsEmbed);
    }

    /// Lets the guest run code-mode programs in `sandbox`.
    ///
    /// Every program runs under the guest's own limits, each lowered to
    /// `cap`'s: the guest cannot ask for more memory, fuel or time than this.
    #[must_use]
    pub fn with_script_sandbox(
        self,
        sandbox: Arc<dyn trogonai_harness_host::script_sandbox::ScriptSandbox>,
        cap: trogonai_harness_host::script_sandbox::ScriptLimits,
    ) -> Self {
        self.script_runs.install(sandbox, cap);
        self
    }

    /// Lets the guest open language servers through `opener`, for workspace
    /// roots inside `workspace` only.
    #[must_use]
    pub fn with_language_sessions(
        self,
        opener: language_service::LanguageOpenFn,
        workspace: std::path::PathBuf,
    ) -> Self {
        self.language_runs.install(opener, workspace);
        self
    }

    /// Replaces the default budget the guest runs under.
    #[must_use]
    pub fn with_budget(mut self, budget: ResourceBudget) -> Self {
        self.limits = budget.store_limits();
        self
    }

    /// The handle that interrupts the guest this state will run.
    ///
    /// Take it before the state moves into a store; every clone points at
    /// the same request.
    #[must_use]
    pub fn interruption(&self) -> Interruption {
        self.interruption.clone()
    }

    /// Returns the generation-bound capability catalog for this instance.
    #[must_use]
    pub fn capability_catalog(&self) -> CapabilityCatalog {
        self.authority.snapshot()
    }

    /// Changes live service availability without changing its host grant.
    pub fn set_capability_availability(
        &mut self,
        capability: Capability,
        available: bool,
    ) -> Result<AuthorityEpoch, CapabilityError> {
        if !self.granted_capabilities.contains(&capability) {
            return Err(CapabilityError::NotGranted);
        }
        if available {
            self.available_capabilities.insert(capability);
        } else {
            self.available_capabilities.remove(&capability);
        }
        if declared_capabilities(self.authority.snapshot().profile()).contains(&capability) {
            let before = self.authority.epoch();
            let after = self.authority.set_available(capability, available)?;
            if after != before {
                self.invocations.shutdown();
            }
            return Ok(after);
        }
        Ok(self.authority.epoch())
    }

    /// Revokes a grant and invalidates every catalog minted before it.
    pub fn revoke_capability(&mut self, capability: Capability) -> Result<AuthorityEpoch, CapabilityError> {
        self.granted_capabilities.remove(&capability);
        self.available_capabilities.remove(&capability);
        if declared_capabilities(self.authority.snapshot().profile()).contains(&capability) {
            let before = self.authority.epoch();
            let after = self.authority.revoke(capability)?;
            if after != before {
                self.invocations.shutdown();
            }
            return Ok(after);
        }
        Ok(self.authority.epoch())
    }

    /// Grants capabilities whose backing services the host has installed.
    #[must_use]
    pub fn with_available_capabilities(mut self, capabilities: impl IntoIterator<Item = Capability>) -> Self {
        for capability in capabilities {
            self.make_capability_available(capability);
        }
        self
    }

    #[expect(
        clippy::expect_used,
        reason = "only capabilities the active profile declares are granted, and a declared capability is always grantable"
    )]
    fn make_capability_available(&mut self, capability: Capability) {
        self.granted_capabilities.insert(capability);
        self.available_capabilities.insert(capability);
        if declared_capabilities(self.authority.snapshot().profile()).contains(&capability) {
            self.authority
                .grant(capability)
                .expect("capability is declared for the active profile");
            self.authority
                .set_available(capability, true)
                .expect("capability was granted");
        }
    }

    #[expect(
        clippy::expect_used,
        reason = "only capabilities the active profile declares are granted, and a declared capability is always grantable"
    )]
    fn activate_profile(&mut self, profile: ComponentProfile) {
        let authority = CapabilityAuthority::new(profile);
        for capability in self.granted_capabilities.iter().copied() {
            if declared_capabilities(profile).contains(&capability) {
                authority
                    .grant(capability)
                    .expect("capability is declared for the selected profile");
                if self.available_capabilities.contains(&capability) {
                    authority
                        .set_available(capability, true)
                        .expect("capability was granted");
                }
            }
        }
        self.authority = authority;
    }
}

fn invocation_tool_error(error: InvocationError) -> core::trogonstack::trogonai::host_tools::ToolError {
    match error {
        InvocationError::Cancelled => core::trogonstack::trogonai::host_tools::ToolError::Cancelled,
        InvocationError::Deadline => core::trogonstack::trogonai::host_tools::ToolError::Deadline,
        InvocationError::Unavailable | InvocationError::Revoked => {
            core::trogonstack::trogonai::host_tools::ToolError::Denied
        }
        InvocationError::InvalidIdentity
        | InvocationError::InvalidWorkspace
        | InvocationError::InvalidBudget
        | InvocationError::Duplicate => core::trogonstack::trogonai::host_tools::ToolError::InvalidRequest,
    }
}

fn validated_tool_result_bytes(result: &core::trogonstack::trogonai::host_tools::ToolResult) -> Option<u64> {
    let mut bytes = u64::try_from(result.call_id.len()).ok()?;
    for content in &result.content {
        let content_bytes = match content {
            RichContent::Text(text) => u64::try_from(text.len()).ok()?,
            RichContent::Json(json) => {
                serde_json::from_str::<serde_json::Value>(json).ok()?;
                u64::try_from(json.len()).ok()?
            }
            RichContent::Image(image) => {
                if !valid_media_type(&image.media_type) {
                    return None;
                }
                u64::try_from(image.data.len())
                    .ok()?
                    .saturating_add(u64::try_from(image.alt.as_deref().unwrap_or_default().len()).ok()?)
            }
            RichContent::LinkedResource(resource) => {
                resource.uri.parse::<http::Uri>().ok()?;
                if resource
                    .media_type
                    .as_deref()
                    .is_some_and(|media_type| !valid_media_type(media_type))
                {
                    return None;
                }
                u64::try_from(resource.uri.len())
                    .ok()?
                    .saturating_add(u64::try_from(resource.text.as_deref().unwrap_or_default().len()).ok()?)
            }
        };
        bytes = bytes.checked_add(content_bytes)?;
    }
    for path in &result.touched_paths {
        if !valid_result_path(path) {
            return None;
        }
        bytes = bytes.checked_add(u64::try_from(path.len()).ok()?)?;
    }
    if let Some(read) = &result.read {
        if !valid_result_path(&read.path) || read.content_hash.sha256.len() != 32 {
            return None;
        }
        bytes = bytes
            .checked_add(u64::try_from(read.path.len()).ok()?)?
            .checked_add(32)?;
    }
    for field in &result.metadata {
        if field.name.is_empty() || field.name.chars().any(char::is_control) {
            return None;
        }
        bytes = bytes
            .checked_add(u64::try_from(field.name.len()).ok()?)?
            .checked_add(u64::try_from(field.value.len()).ok()?)?;
    }
    if let Some(spill) = &result.spill {
        if spill.id.is_empty()
            || spill
                .media_type
                .as_deref()
                .is_some_and(|media_type| !valid_media_type(media_type))
        {
            return None;
        }
        bytes = bytes
            .checked_add(u64::try_from(spill.id.len()).ok()?)?
            .checked_add(u64::try_from(spill.preview.as_deref().unwrap_or_default().len()).ok()?)?;
    }
    Some(bytes)
}

fn valid_result_path(value: &str) -> bool {
    !value.is_empty() && !value.chars().any(char::is_control)
}

fn valid_media_type(value: &str) -> bool {
    let Some((kind, subtype)) = value.split_once('/') else {
        return false;
    };
    !kind.is_empty()
        && !subtype.is_empty()
        && value.is_ascii()
        && !value
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
}

#[derive(Debug, Default)]
struct DeniedPolicy;

impl HostPolicy for DeniedPolicy {}

struct IsolatedTerminalPolicy(Arc<dyn NativeTerminalCapability>);

impl HostPolicy for IsolatedTerminalPolicy {
    fn terminal(&self) -> Option<&dyn NativeTerminalCapability> {
        Some(self.0.as_ref())
    }

    fn session_access(&self) -> Result<(), core::trogonstack::trogonai::session_store::SessionError> {
        Ok(())
    }
}

#[derive(Debug, Default)]
struct InMemoryPolicy;

impl HostPolicy for InMemoryPolicy {
    fn workspace_info(
        &self,
    ) -> Result<
        Option<core::trogonstack::trogonai::workspace::WorkspaceInfo>,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    > {
        Ok(Some(core::trogonstack::trogonai::workspace::WorkspaceInfo {
            root: "/workspace".to_owned(),
            cwd: "/workspace".to_owned(),
            home: "/home/test".to_owned(),
            git_available: false,
            ephemeral: true,
            permission: core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
        }))
    }

    fn config_access(&self) -> Result<(), core::trogonstack::trogonai::config_store::ConfigError> {
        Ok(())
    }

    fn session_access(&self) -> Result<(), core::trogonstack::trogonai::session_store::SessionError> {
        Ok(())
    }

    fn oauth_access(&self) -> Result<(), oauth_storage::trogonstack::trogonai::oauth_store::OauthStoreError> {
        Ok(())
    }

    fn clipboard_access(&self) -> Result<(), core::trogonstack::trogonai::clipboard::ClipboardError> {
        Ok(())
    }

    fn history_access(&self) -> Result<(), core::trogonstack::trogonai::prompt_history::HistoryError> {
        Ok(())
    }

    fn result_store_access(&self) -> Result<(), core::trogonstack::trogonai::result_store::ResultStoreError> {
        Ok(())
    }

    fn execute(
        &self,
        _command: String,
        _timeout_ms: u32,
    ) -> Result<
        core::trogonstack::trogonai::workspace::CommandResult,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    > {
        Err(core::trogonstack::trogonai::workspace::WorkspaceError::Denied)
    }
}

#[derive(Debug, Default)]
struct DeniedHttp;

impl WasiHttpHooks for DeniedHttp {
    fn is_supported_scheme(&mut self, _scheme: &Scheme) -> bool {
        false
    }
}

impl Default for HostState {
    fn default() -> Self {
        Self::denied()
    }
}

impl WasiView for HostState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl WasiHttpView for HostState {
    fn http(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            ctx: &mut self.http,
            table: &mut self.table,
            hooks: self.http_hooks.as_mut(),
        }
    }
}

fn terminal_engine_with_strategy(strategy: Strategy) -> anyhow::Result<Engine> {
    let mut config = Config::new();
    config.wasm_component_model_async(true);
    config.epoch_interruption(true);
    config.strategy(strategy);
    if strategy == Strategy::Cranelift {
        config.cranelift_opt_level(OptLevel::None);
    }
    Ok(Engine::new(&config)?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminalCompiler {
    Cranelift,
    Winch,
}

fn terminal_compiler_for(bytes: &[u8]) -> TerminalCompiler {
    if !(cfg!(target_arch = "x86_64") || cfg!(target_arch = "aarch64")) {
        return TerminalCompiler::Cranelift;
    }

    let mut features = WasmFeatures::default();
    let mut unsupported = WasmFeatures::GC
        | WasmFeatures::FUNCTION_REFERENCES
        | WasmFeatures::RELAXED_SIMD
        | WasmFeatures::TAIL_CALL
        | WasmFeatures::LEGACY_EXCEPTIONS
        | WasmFeatures::STACK_SWITCHING
        | WasmFeatures::SIMD;
    if cfg!(target_arch = "aarch64") {
        unsupported |= WasmFeatures::THREADS;
    }
    features.remove(unsupported);
    match Validator::new_with_features(features).validate_all(bytes) {
        Ok(_) => TerminalCompiler::Winch,
        Err(_) => TerminalCompiler::Cranelift,
    }
}

impl TerminalCompiler {
    fn engine(self) -> anyhow::Result<Engine> {
        terminal_engine_with_strategy(match self {
            Self::Cranelift => Strategy::Cranelift,
            Self::Winch => Strategy::Winch,
        })
    }
}

fn load_terminal_component(engine: &Engine, selected_bytes: &[u8], path: &Path) -> anyhow::Result<Component> {
    let component = Component::new(engine, selected_bytes)?;
    check_component_imports(engine, component, path)
}

/// Applies registration policy before loading and validating optional role worlds.
pub fn load_role_component(
    engine: &Engine,
    path: impl AsRef<Path>,
    role: ComponentRole,
    package: ContractPackage,
    version: ContractVersion,
) -> Result<Component, RoleLoadError> {
    validate_role_registration(role, package, version).map_err(RoleLoadError::Registration)?;
    let component = load_component(engine, path).map_err(RoleLoadError::Component)?;
    crate::component_roles::validate_role_world(engine, &component, role).map_err(RoleLoadError::Component)?;
    Ok(component)
}

/// Creates the store one guest instance runs in.
///
/// The store enforces `state`'s [`ResourceBudget`] and checks `state`'s
/// [`Interruption`] at every epoch tick: an interrupted guest traps, and an
/// uninterrupted one yields to the async executor so host futures sharing
/// the executor keep moving while the guest is busy.
pub fn store(engine: &Engine, state: HostState) -> Store<HostState> {
    let mut store = Store::new(engine, state);
    store.limiter(|state| &mut state.limits);
    store.set_epoch_deadline(1);
    store.epoch_deadline_callback(|store| {
        if store.data().interruption.deliver() {
            Err(wasmtime::Error::msg(INTERRUPTED))
        } else {
            Ok(UpdateDeadline::Yield(1))
        }
    });
    store
}

/// Creates a linker containing all Preview 3 WASI and `core` imports.
pub fn core_linker(engine: &Engine) -> anyhow::Result<Linker<HostState>> {
    let mut linker = Linker::new(engine);
    wasmtime_wasi::p3::add_to_linker(&mut linker)?;
    wasmtime_wasi_http::p3::add_to_linker(&mut linker)?;
    hosts::add_core_imports(&mut linker)?;
    Ok(linker)
}

/// Creates a linker containing all Preview 3 WASI and `embed` imports.
pub fn embed_linker(engine: &Engine) -> anyhow::Result<Linker<HostState>> {
    let mut linker = core_linker(engine)?;
    hosts::add_image_imports(&mut linker)?;
    Ok(linker)
}

/// Creates the additive opt-in host-skills embedding linker without altering
/// any existing world or linker.
pub fn skills_embed_linker(engine: &Engine) -> anyhow::Result<Linker<HostState>> {
    let mut linker = embed_linker(engine)?;
    host_skills::add_to_linker(&mut linker)?;
    Ok(linker)
}

/// Instantiates a `skills-embed` component while explicitly activating
/// [`ComponentProfile::SkillsEmbed`] on `state` at the embedding edge.
pub async fn instantiate_skills_embed(
    engine: &Engine,
    component: &Component,
    mut state: HostState,
) -> anyhow::Result<(Store<HostState>, skills_embed::SkillsEmbed)> {
    state.activate_profile(ComponentProfile::SkillsEmbed);
    let linker = skills_embed_linker(engine)?;
    let mut store = store(engine, state);
    let instance = skills_embed::SkillsEmbed::instantiate_async(&mut store, component, &linker).await?;
    Ok((store, instance))
}

/// Creates the additive durable embedding linker without altering the old world.
pub fn durable_embed_linker(engine: &Engine) -> anyhow::Result<Linker<HostState>> {
    let mut linker = embed_linker(engine)?;
    durable_embed::trogonstack::trogonai::durable_journal_v1::add_to_linker::<_, wasmtime::component::HasSelf<_>>(
        &mut linker,
        |state| state,
    )?;
    Ok(linker)
}

/// Creates the opt-in bound linker without changing any existing linker.
pub fn durable_bound_embed_linker(engine: &Engine) -> anyhow::Result<Linker<HostState>> {
    let mut linker = durable_embed_linker(engine)?;
    host_provider_binding::add_to_linker(&mut linker)?;
    Ok(linker)
}

/// Creates a linker containing all Preview 3 WASI and `terminal` imports.
pub fn terminal_linker(engine: &Engine) -> anyhow::Result<Linker<HostState>> {
    let mut linker = Linker::new(engine);
    wasmtime_wasi::p3::add_to_linker(&mut linker)?;
    wasmtime_wasi_http::p3::add_to_linker(&mut linker)?;
    hosts::add_core_imports(&mut linker)?;
    hosts::add_terminal_imports(&mut linker)?;
    Ok(linker)
}

/// Loads and runs an `trogonai-harness-core.wasm` lifecycle with default-denied state.
pub async fn run_core(path: impl AsRef<Path>) -> anyhow::Result<()> {
    run_core_with_state(path, HostState::denied(), None).await
}

/// Loads and runs an `trogonai-harness-core.wasm` lifecycle with caller-supplied host state.
///
/// `configuration` is handed to the component's `initialize` verbatim; the
/// component decides whether the bytes are acceptable.
pub async fn run_core_with_state(
    path: impl AsRef<Path>,
    mut state: HostState,
    configuration: Option<Vec<u8>>,
) -> anyhow::Result<()> {
    state.activate_profile(ComponentProfile::Core);
    let engine = engine()?;
    let component = load_component(&engine, path)?;
    let linker = core_linker(&engine)?;
    let mut store = store(&engine, state);
    let _ticker = EpochTicker::start(&engine, EPOCH_TICK);
    let instance = core::Core::instantiate_async(&mut store, &component, &linker).await?;
    let lifecycle = instance.trogonstack_trogonai_core_lifecycle();
    let options = core::exports::trogonstack::trogonai::core_lifecycle::Initialization { configuration };
    lifecycle_step(
        store
            .run_concurrent(async |accessor| lifecycle.call_initialize(accessor, options).await)
            .await,
        "core initialize",
    )?;
    let interruption = store.data().interruption();
    let ran = interruptible(
        &interruption,
        store.run_concurrent(async |accessor| lifecycle.call_run(accessor).await),
        "core run",
    )
    .await;
    if ran
        .as_ref()
        .err()
        .is_some_and(|error| error.is::<GuestShutdownUnavailableError>())
    {
        return ran;
    }
    let shut_down = lifecycle_step(
        store
            .run_concurrent(async |accessor| lifecycle.call_shutdown(accessor).await)
            .await,
        "core shutdown",
    );
    settle_lifecycle(ran, shut_down)
}

/// Flattens one lifecycle call: a wasmtime failure, a concurrent-run failure,
/// or the guest's own typed error, each reported under `step`.
fn lifecycle_step<E: std::fmt::Debug>(
    outcome: wasmtime::Result<wasmtime::Result<Result<(), E>>>,
    step: &str,
) -> anyhow::Result<()> {
    outcome
        .and_then(|inner| inner)
        .map_err(|error| error.context(format!("{step} failed")))?
        .map_err(|error| anyhow::anyhow!("{step} failed: {error:?}"))
}

/// Runs `call` until it finishes or the host interrupts the guest.
///
/// Active guest execution can trap at an epoch check; that runtime failure
/// makes guest shutdown unavailable. A guest waiting on host work can instead
/// have its driver abandoned. These are distinct cleanup dispositions.
async fn interruptible<E: std::fmt::Debug>(
    interruption: &Interruption,
    call: impl Future<Output = wasmtime::Result<wasmtime::Result<Result<(), E>>>>,
    step: &str,
) -> anyhow::Result<()> {
    let outcome = tokio::select! {
        biased;
        outcome = call => {
            let runtime_failed = matches!(&outcome, Err(_) | Ok(Err(_)));
            let result = lifecycle_step(outcome, step);
            if runtime_failed {
                result.map_err(|error| error.context(GuestShutdownUnavailableError))
            } else {
                result
            }
        },
        () = interruption.until_requested() => Err(anyhow::anyhow!("{step} failed: {INTERRUPTED}")),
    };
    interruption.deliver();
    outcome
}

/// Combines a run result with its attempted guest shutdown.
///
/// This is used only while the store remains eligible for guest entry.
/// Runtime failures are classified before settlement, because a poisoned store
/// cannot execute shutdown.
fn settle_lifecycle(ran: anyhow::Result<()>, shut_down: anyhow::Result<()>) -> anyhow::Result<()> {
    match (ran, shut_down) {
        (Ok(()), shut_down) => shut_down,
        (Err(run_error), Ok(())) => Err(run_error),
        (Err(run_error), Err(shutdown_error)) => Err(shutdown_error.context(format!("{run_error:#}"))),
    }
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "the startup diagnostic switch is a process-level debugging gate, not a setting the host resolves through its environment provider"
    )
)]
fn terminal_startup_diagnostic_enabled() -> bool {
    std::env::var_os("TROGONAI_AGENT_TERMINAL_STARTUP_DIAGNOSTIC").is_some_and(|value| value == "1")
}

fn note_terminal_startup(enabled: bool, started: std::time::Instant, stage: &str, ok: bool) {
    if enabled {
        let _ = writeln!(
            std::io::stderr().lock(),
            "trogonai-terminal-startup stage={stage} elapsed_ms={} ok={ok}",
            started.elapsed().as_millis()
        );
    }
}

/// Loads and runs an `trogonai-harness-term.wasm` lifecycle with default-denied state.
pub async fn run_terminal(path: impl AsRef<Path>) -> anyhow::Result<()> {
    run_terminal_with_state(path, HostState::denied(), None).await
}

/// Loads and runs an `trogonai-harness-term.wasm` lifecycle with caller-supplied host state.
///
/// `configuration` carries the terminal's launch document (see
/// `trogonai_harness_core::launch_document`) and is handed to `initialize` verbatim; the
/// component refuses bytes it does not understand.
pub async fn run_terminal_with_state(
    path: impl AsRef<Path>,
    mut state: HostState,
    configuration: Option<Vec<u8>>,
) -> anyhow::Result<()> {
    let diagnostic = terminal_startup_diagnostic_enabled();
    let started = std::time::Instant::now();
    state.activate_profile(ComponentProfile::Terminal);
    note_terminal_startup(diagnostic, started, "engine-start", true);
    let path = path.as_ref();
    let bytes = std::fs::read(path)?;
    let compiler = terminal_compiler_for(&bytes);
    note_terminal_startup(
        diagnostic,
        started,
        match compiler {
            TerminalCompiler::Cranelift => "compiler-cranelift",
            TerminalCompiler::Winch => "compiler-winch",
        },
        true,
    );
    let engine = compiler.engine()?;
    note_terminal_startup(diagnostic, started, "load-start", true);
    let component = load_terminal_component(&engine, &bytes, path);
    note_terminal_startup(diagnostic, started, "load", component.is_ok());
    let component = component?;
    let linker = terminal_linker(&engine)?;
    let mut store = store(&engine, state);
    let _ticker = EpochTicker::start(&engine, EPOCH_TICK);
    note_terminal_startup(diagnostic, started, "instantiate-start", true);
    let instantiated = terminal::Terminal::instantiate_async(&mut store, &component, &linker).await;
    note_terminal_startup(diagnostic, started, "instantiate", instantiated.is_ok());
    let instance = instantiated?;
    let lifecycle = instance.trogonstack_trogonai_terminal_lifecycle();
    let options = terminal::exports::trogonstack::trogonai::terminal_lifecycle::Initialization {
        configuration,
        initial_size: None,
    };
    note_terminal_startup(diagnostic, started, "initialize-start", true);
    let initialized = lifecycle_step(
        store
            .run_concurrent(async |accessor| lifecycle.call_initialize(accessor, options).await)
            .await,
        "terminal initialize",
    );
    note_terminal_startup(diagnostic, started, "initialize", initialized.is_ok());
    initialized?;
    let interruption = store.data().interruption();
    let ran = interruptible(
        &interruption,
        store.run_concurrent(async |accessor| lifecycle.call_run(accessor).await),
        "terminal run",
    )
    .await;
    if ran
        .as_ref()
        .err()
        .is_some_and(|error| error.is::<GuestShutdownUnavailableError>())
    {
        return ran;
    }
    let shut_down = lifecycle_step(
        store
            .run_concurrent(async |accessor| lifecycle.call_shutdown(accessor).await)
            .await,
        "terminal shutdown",
    );
    settle_lifecycle(ran, shut_down)
}

#[cfg(test)]
mod terminal_compiler_tests;

#[cfg(test)]
mod isolation_tests;

#[cfg(test)]
mod lifecycle_settlement_tests;

#[cfg(test)]
mod native_policy_tests;

#[cfg(test)]
extern crate self as trogonai_harness_wasmtime_host;

#[cfg(test)]
mod embed_linker_tests;
