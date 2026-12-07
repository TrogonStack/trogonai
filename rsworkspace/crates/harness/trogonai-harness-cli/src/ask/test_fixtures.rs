//! Test doubles and fixtures for `trogonai-agent ask`.

// Built for the CLI's own tests and, under the `test-support` feature, for
// the interactive application's; each uses only part of it.
#![cfg_attr(not(test), allow(dead_code))]

mod constants;

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_agent::context_contract::{
    InitialContextInput, ProviderContext, Registry as ContextRegistry, StaticContextInput, TransientContextInput,
};
use trogonai_harness_agent::runtime_deps::{SurfaceContext, TextEmission};
use trogonai_harness_agent::startup_skills::LoadedSkills;
use trogonai_harness_agent::startup_state::StartupState;
use trogonai_harness_agent::tool_presentation::ToolLifecycleSink;
use trogonai_harness_auth::credentials::{SelectedCredential, StoredKeyReadStatus};
use trogonai_harness_auth::{CredentialResolver, NoOAuthTransport, SessionStore};
use trogonai_harness_config::configured_provider::Registry as ConfiguredProviderRegistry;
use trogonai_harness_config::context_limits::{LimitSource, Limits, Name as ContextLimitName, Resolved};
use trogonai_harness_config::diagnostics::{ConfigDiagnostic, ConfigDiagnosticCause, ConfigLayer};
use trogonai_harness_config::layers::ConfigSource;
use trogonai_harness_config::prompt::{ModelPromptOverlay, PromptPolicy};
use trogonai_harness_config::steps::MaxAgentSteps;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_contracts::hook::ScopeKind;
use trogonai_harness_contracts::permission::PermissionAction;
use trogonai_harness_contracts::provider::ToolChoice;
use trogonai_harness_contracts::tool::TargetEntryKind;
use trogonai_harness_gateway::provider::GatewayProvider;
use trogonai_harness_host::background_process::UnavailableProcesses;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemoryFileSystem, OfflineTransport, ScriptedTransport,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::standard_input::NoStandardInput;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{Clock, NoEnvironment, NoSecretStore, NoUrlOpener, PrivateDirHandle, PrivateStore};
use trogonai_harness_permissions::{PermissionRule, PermissionRuleSet};
use trogonai_harness_session::NativeWritableSession;
use trogonai_harness_session::pristine::PristineDiscardDisposition;
use trogonai_harness_skills::contract::{InvalidMetadataCause, SkillSource};
use trogonai_harness_skills::diagnostic::{SkillDiagnostic, SkillDiagnosticCause, SkillDiagnosticScope};
use trogonai_harness_skills::skill::{Skill, SkillName};
use trogonai_harness_tooling::modes::{Mode, Modes, ReadOnlyTools};
use trogonai_harness_types::HttpStatus;
use trogonai_harness_types::ModeId;
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::config::CredentialSource;
use trogonai_harness_types::gateway::Credential;
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::lifecycle::{StartedTool, ToolActivityKind, ToolLifecycleEvent};
use trogonai_harness_types::lifecycle_id::ToolLifecycleId;
use trogonai_harness_types::recovery::{
    Attempt, ModelRecoveryAction, ModelRecoveryCause, RetryProgress, RouteRecoveryKind, RouteRecoveryStatus,
};
use trogonai_harness_types::{ToolCallId, ToolName, UserTurn};
use trogonai_harness_workspace::access::WorkspaceAccess;
use trogonai_harness_workspace::root::WorkspaceRoot;

use crate::ask::run::{
    self, AskContext, DiscardPristineSessionFn, InitializeSessionStoresFn, IsTtyFn, LoadMcpRuntimeFn,
    LoadStartupStateFn, PermissionApprovalPromptResult, PermissionPromptAvailability, ProcessQueuedPromptFn,
    ReadPermissionApprovalFn, RunDeps, StdinSource, WriteFn, WritePermissionPromptFn,
};
#[cfg(test)]
pub(crate) use constants::TINY_PNG;
pub(crate) use constants::{TEST_REGISTRY_STATIC_CONTEXT, TEST_REGISTRY_TRANSIENT_CONTEXT};

/// A mode id a static string is known to satisfy.
fn mode_id(raw: &str) -> ModeId {
    ModeId::new(raw).expect("a static mode id")
}

pub(crate) fn test_modes() -> Vec<Mode> {
    vec![Mode::new(mode_id("inspect"), "Inspect").confirming(PermissionMode::Ask)]
}

pub(crate) fn test_mode_registry() -> Modes {
    Modes::new(mode_id("inspect"), ReadOnlyTools::default(), test_modes())
}

#[derive(Debug, Default)]
pub(crate) struct TestModelPromptOverlay;

impl ModelPromptOverlay for TestModelPromptOverlay {
    fn overlay_for(&self, model: &str) -> Option<&str> {
        (model == "model").then_some("test model overlay")
    }
}

/// Answers "no MCP runtime is available", unconditionally.
pub(crate) fn test_no_mcp_runtime() -> LoadMcpRuntimeFn {
    Arc::new(|_capabilities| Ok(None))
}

/// Everything a [`run::Config`] fixture needs somewhere to live, so the
/// [`CredentialResolver`] it hands out has something stable to borrow.
///
/// Mirrors `crate::surface::test_config::TestConfigDeps`: [`run::Config`]
/// borrows a `CredentialResolver`, which itself borrows the session store,
/// secret store, OAuth transport, environment and clock it was built from, so
/// a struct cannot hold both those owned pieces and a reference into itself.
/// [`Self::new`] owns everything, and [`Self::config`] borrows from it,
/// taking the resolver as a parameter rather than storing it:
///
/// ```ignore
/// let deps = TestAskConfigDeps::new();
/// let resolver = deps.credential_resolver();
/// let cfg = deps.config(&resolver);
/// ```
pub struct TestAskConfigDeps {
    /// Never read: `sessions` was built over its own clone of this, and of
    /// [`Self::timer`]. Both stay here so this struct keeps the shape of the
    /// `crate::surface::test_config::TestConfigDeps` it mirrors, which
    /// records the same two fields the same way.
    #[expect(dead_code, reason = "kept to mirror TestConfigDeps; sessions holds its own clone")]
    private_dir: Arc<MemoryPrivateDir>,
    clock: Arc<FixedClock>,
    /// Never read. See [`Self::private_dir`].
    #[expect(dead_code, reason = "kept to mirror TestConfigDeps; sessions holds its own clone")]
    timer: Arc<FixedTimer>,
    sessions: SessionStore,
    secrets: NoSecretStore,
    oauth_transport: NoOAuthTransport,
    env: NoEnvironment,
    gateway_provider: GatewayProvider<OfflineTransport>,
    mode_registry: Modes,
    background_process_provider: UnavailableProcesses,
    url_opener: NoUrlOpener,
    overlay: Arc<TestModelPromptOverlay>,
    configured_providers: ConfiguredProviderRegistry,
}

impl Default for TestAskConfigDeps {
    fn default() -> Self {
        Self::new()
    }
}

impl TestAskConfigDeps {
    /// Builds every owned dependency [`Self::config`] needs to borrow from.
    #[must_use]
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            fallible_new,
            reason = "the credential is the literal `rust-fixture-key`, which is non-empty, so it cannot be rejected for any caller"
        )
    )]
    pub fn new() -> Self {
        let private_dir = MemoryPrivateDir::new();
        let clock = Arc::new(FixedClock::new());
        let timer = Arc::new(FixedTimer::on((*clock).clone()));
        let sessions = SessionStore::new(
            PrivateStore::new(Arc::clone(&private_dir) as Arc<dyn PrivateDirHandle>),
            Arc::clone(&clock) as Arc<dyn Clock>,
            Arc::clone(&timer) as Arc<dyn trogonai_harness_host::Timer>,
        );
        let credential = Credential::new("rust-fixture-key").expect("a non-empty credential");
        Self {
            private_dir,
            clock,
            timer,
            sessions,
            secrets: NoSecretStore,
            oauth_transport: NoOAuthTransport,
            env: NoEnvironment,
            gateway_provider: GatewayProvider::new(OfflineTransport, credential),
            mode_registry: test_mode_registry(),
            background_process_provider: UnavailableProcesses,
            url_opener: NoUrlOpener,
            overlay: Arc::new(TestModelPromptOverlay),
            configured_providers: ConfiguredProviderRegistry::default(),
        }
    }

    /// A credential resolver over this fixture's own sessions, secrets,
    /// transport, environment and clock.
    #[must_use]
    pub fn credential_resolver(&self) -> CredentialResolver<'_> {
        CredentialResolver::new(
            &self.sessions,
            &self.secrets,
            &self.oauth_transport,
            &self.env,
            self.clock.as_ref(),
        )
        .with_configured_providers(&self.configured_providers)
    }

    /// The fixture itself.
    ///
    /// `skill_root_policy` and `devbox_provider` are not set: neither field
    /// exists on [`run::Config`], per its own doc comment, which lands them
    /// on `AskContext` instead.
    #[must_use]
    pub fn config<'a>(&'a self, credential_resolver: &'a CredentialResolver<'a>) -> run::Config<'a, OfflineTransport> {
        run::Config {
            command_usage: "ask [--auto|--yolo] [--image PATH] [--json] [--no-save] [--no-color] [--resume <last|id>|--resume-id <id>] [--] <prompt>",
            default_model: "model",
            default_agent_step_limit: MaxAgentSteps::from_count(4),
            gateway_retry_count: 1,
            gateway_chat_url: "https://rust-fixture.invalid/chat",
            gateway_models_path: "/models",
            gateway_provider: &self.gateway_provider,
            session_title_generation: true,
            run_modifiers: crate::surface::parse::LaunchModifiers::default(),
            secret_store: &self.secrets,
            prompt_policy: PromptPolicy::new("system")
                .with_overlay(Arc::clone(&self.overlay) as Arc<dyn ModelPromptOverlay>),
            ignored_list_entries: Vec::new(),
            max_list_entries: 10,
            max_read_file_bytes: 1024,
            max_read_file_lines: 100,
            max_read_file_line_len: 200,
            max_command_output_bytes: 4096,
            max_tool_result_bytes: 4096,
            max_history_turns: 2,
            load_mcp_runtime: test_no_mcp_runtime(),
            context_limit_overrides: Vec::new(),
            additional_directories: Vec::new(),
            saved_directories_suppressed: false,
            url_opener: &self.url_opener,
            mode_registry: &self.mode_registry,
            background_process_provider: &self.background_process_provider,
            credential_resolver,
            search_provider: Arc::new(crate::entry::UnavailableSearchProvider::default()),
            gateway_credential: None,
            command_shell: Arc::new(crate::ask::fixed_command_shell_for_test()),
            skill_symlink_authorities: trogonai_harness_skills::SharedSymlinkAuthorities::default(),
            skill_load_log: trogonai_harness_skills::SkillLoadLog::default(),
        }
    }
}

/// A [`Clone`] handle onto one shared [`ScriptedTransport`], the way
/// [`FixedClock`] is a `Clone` handle onto one shared clock: cloning shares
/// the same queued replies and the same `sent` log rather than forking them.
/// [`ScriptedTransport`] itself cannot implement `Clone`, since its state
/// lives behind a [`Mutex`], but every transport-generic seam in `ask::run`
/// (`RunDeps<T>`, `Config<'_, T>`, `GatewayProvider<T>`, `AskContext<'_, T>`)
/// requires `T: Clone` so it can hand the same provider down into a
/// subagent's own turn (`subagent_child.rs`'s `gateway_provider.clone()`).
/// Wrapping the shared state in an `Arc` is what lets a scripted-transport
/// test satisfy that bound without losing the one script both the parent
/// and the child turn read from.
#[derive(Clone)]
pub(crate) struct SharedScriptedTransport {
    script: Arc<ScriptedTransport>,
    gate: Option<Arc<trogonai_harness_host::memory::RequestGate>>,
}

impl SharedScriptedTransport {
    #[must_use]
    pub fn new(transport: ScriptedTransport) -> Self {
        Self {
            script: Arc::new(transport),
            gate: None,
        }
    }

    /// The same script, except that a request `gate` holds waits for the gate
    /// to open before it reads its answer.
    #[must_use]
    pub(crate) fn held_by(self, gate: Arc<trogonai_harness_host::memory::RequestGate>) -> Self {
        Self {
            gate: Some(gate),
            ..self
        }
    }

    /// The requests every clone of this handle has seen sent, oldest first.
    #[must_use]
    pub(crate) fn sent(&self) -> Vec<trogonai_harness_host::HttpRequest> {
        self.script.sent()
    }
}

#[async_trait]
impl trogonai_harness_host::HttpTransport for SharedScriptedTransport {
    async fn send(
        &self,
        request: trogonai_harness_host::HttpRequest,
    ) -> Result<trogonai_harness_host::HttpResponse, trogonai_harness_host::HttpError> {
        if let Some(gate) = self.gate.as_deref().filter(|gate| gate.holds(&request)) {
            gate.pass().await;
        }
        self.script.send(request).await
    }
}

/// [`TestAskConfigDeps`]'s sibling for a run that talks to a
/// [`SharedScriptedTransport`] instead of the offline one: same shape, same
/// fields, only the gateway provider's transport differs. Kept separate
/// rather than making [`TestAskConfigDeps`] generic, since fifty-odd call
/// sites already depend on it resolving to `OfflineTransport` without a
/// turbofish.
pub(crate) struct ScriptedAskConfigDeps {
    #[cfg_attr(
        test,
        expect(dead_code, reason = "kept to mirror TestAskConfigDeps; sessions holds its own clone")
    )]
    private_dir: Arc<MemoryPrivateDir>,
    clock: Arc<FixedClock>,
    #[cfg_attr(
        test,
        expect(dead_code, reason = "kept to mirror TestAskConfigDeps; sessions holds its own clone")
    )]
    timer: Arc<FixedTimer>,
    sessions: SessionStore,
    secrets: NoSecretStore,
    oauth_transport: NoOAuthTransport,
    env: NoEnvironment,
    gateway_provider: GatewayProvider<SharedScriptedTransport>,
    mode_registry: Modes,
    background_process_provider: UnavailableProcesses,
    url_opener: NoUrlOpener,
    overlay: Arc<TestModelPromptOverlay>,
    configured_providers: ConfiguredProviderRegistry,
}

impl ScriptedAskConfigDeps {
    /// Builds every owned dependency [`Self::config`] needs to borrow from,
    /// over the given transport.
    #[must_use]
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            fallible_new,
            reason = "the credential is the literal `rust-fixture-key`, which is non-empty, so it cannot be rejected for any caller"
        )
    )]
    pub fn new(transport: SharedScriptedTransport) -> Self {
        let private_dir = MemoryPrivateDir::new();
        let clock = Arc::new(FixedClock::new());
        let timer = Arc::new(FixedTimer::on((*clock).clone()));
        let sessions = SessionStore::new(
            PrivateStore::new(Arc::clone(&private_dir) as Arc<dyn PrivateDirHandle>),
            Arc::clone(&clock) as Arc<dyn Clock>,
            Arc::clone(&timer) as Arc<dyn trogonai_harness_host::Timer>,
        );
        let credential = Credential::new("rust-fixture-key").expect("a non-empty credential");
        Self {
            private_dir,
            clock,
            timer,
            sessions,
            secrets: NoSecretStore,
            oauth_transport: NoOAuthTransport,
            env: NoEnvironment,
            gateway_provider: GatewayProvider::new(transport, credential),
            mode_registry: test_mode_registry(),
            background_process_provider: UnavailableProcesses,
            url_opener: NoUrlOpener,
            overlay: Arc::new(TestModelPromptOverlay),
            configured_providers: ConfiguredProviderRegistry::default(),
        }
    }

    /// A credential resolver over this fixture's own sessions, secrets,
    /// transport, environment and clock.
    #[must_use]
    pub fn credential_resolver(&self) -> CredentialResolver<'_> {
        CredentialResolver::new(
            &self.sessions,
            &self.secrets,
            &self.oauth_transport,
            &self.env,
            self.clock.as_ref(),
        )
        .with_configured_providers(&self.configured_providers)
    }

    /// Same fixture [`TestAskConfigDeps::config`] builds, over
    /// [`ScriptedTransport`] instead of [`OfflineTransport`].
    #[must_use]
    pub fn config<'a>(
        &'a self,
        credential_resolver: &'a CredentialResolver<'a>,
    ) -> run::Config<'a, SharedScriptedTransport> {
        run::Config {
            command_usage: "ask [--auto|--yolo] [--image PATH] [--json] [--no-save] [--no-color] [--resume <last|id>|--resume-id <id>] [--] <prompt>",
            default_model: "model",
            default_agent_step_limit: MaxAgentSteps::from_count(4),
            gateway_retry_count: 1,
            gateway_chat_url: "https://rust-fixture.invalid/chat",
            gateway_models_path: "/models",
            gateway_provider: &self.gateway_provider,
            session_title_generation: true,
            run_modifiers: crate::surface::parse::LaunchModifiers::default(),
            secret_store: &self.secrets,
            prompt_policy: PromptPolicy::new("system")
                .with_overlay(Arc::clone(&self.overlay) as Arc<dyn ModelPromptOverlay>),
            ignored_list_entries: Vec::new(),
            max_list_entries: 10,
            max_read_file_bytes: 1024,
            max_read_file_lines: 100,
            max_read_file_line_len: 200,
            max_command_output_bytes: 4096,
            max_tool_result_bytes: 4096,
            max_history_turns: 2,
            load_mcp_runtime: test_no_mcp_runtime(),
            context_limit_overrides: Vec::new(),
            additional_directories: Vec::new(),
            saved_directories_suppressed: false,
            url_opener: &self.url_opener,
            mode_registry: &self.mode_registry,
            background_process_provider: &self.background_process_provider,
            credential_resolver,
            search_provider: Arc::new(crate::entry::UnavailableSearchProvider::default()),
            gateway_credential: None,
            command_shell: Arc::new(crate::ask::fixed_command_shell_for_test()),
            skill_symlink_authorities: trogonai_harness_skills::SharedSymlinkAuthorities::default(),
            skill_load_log: trogonai_harness_skills::SkillLoadLog::default(),
        }
    }
}

async fn unreachable_commit_attempt_scripted() -> trogonai_harness_config::settings_store::CommitAttempt {
    unreachable!("test_prompt_run_deps_scripted leaves persist_yolo_acknowledgment unexercised")
}

async fn unreachable_pristine_discard_scripted(_session: NativeWritableSession) -> PristineDiscardDisposition {
    unreachable!("test_prompt_run_deps_scripted leaves discard_pristine_session unexercised")
}

/// [`RunDeps<SharedScriptedTransport>`] wired the way [`test_prompt_run_deps_with_process`]
/// wires [`RunDeps<OfflineTransport>`], talking to `transport` through both
/// the host and (via [`ScriptedAskConfigDeps`]) the gateway provider a
/// caller builds separately. A sibling of [`test_prompt_run_deps_with_process`]
/// rather than a generalization of it, for the reason [`ScriptedAskConfigDeps`]
/// gives for not generalizing [`TestAskConfigDeps`].
#[must_use]
pub(crate) fn test_prompt_run_deps_scripted(
    transport: SharedScriptedTransport,
    process: ProcessQueuedPromptFn<SharedScriptedTransport>,
) -> RunDeps<SharedScriptedTransport> {
    // One `FixedClock`, shared with the timer below: `FixedTimer::sleep`
    // only advances the clock it was built on (`trogonai_harness_host/src/memory.rs`), so
    // two separate `FixedClock::new()` instances here leave a retry loop
    // reading a deadline off a clock its own sleeps never move, turning a
    // bounded wait into an unbounded spin.
    let fixed_clock = FixedClock::new();
    let clock: Arc<dyn Clock> = Arc::new(fixed_clock.clone());
    let write_stdout: WriteFn = Arc::new(|_text| Ok(()));
    let write_stderr: WriteFn = Arc::new(|_text| Ok(()));
    let write_permission_prompt: WritePermissionPromptFn =
        Rc::new(|_text| Ok(PermissionPromptAvailability::Unavailable));
    let read_permission_approval: ReadPermissionApprovalFn =
        Rc::new(|| Box::pin(async { Ok(PermissionApprovalPromptResult::Unavailable) }));
    let is_not_tty: IsTtyFn = Rc::new(|| false);
    let load_startup_state: LoadStartupStateFn = Rc::new(|default_model, default_agent_step_limit, _run| {
        Ok(test_present_key_startup(default_model, default_agent_step_limit))
    });
    let load_startup_state_with_auth_mode = Rc::clone(&load_startup_state);
    let initialize_session_stores: InitializeSessionStoresFn<SharedScriptedTransport> =
        Rc::new(|_ctx| Box::pin(std::future::ready(Ok(()))));
    let discard_pristine_session: DiscardPristineSessionFn<SharedScriptedTransport> =
        Rc::new(|_ctx: &AskContext<'_, SharedScriptedTransport>, session| {
            Box::pin(unreachable_pristine_discard_scripted(session))
                as Pin<Box<dyn Future<Output = PristineDiscardDisposition>>>
        });

    RunDeps {
        write_stdout,
        write_stderr,
        write_permission_prompt,
        read_permission_approval,
        stdin_is_tty: Rc::clone(&is_not_tty),
        stdout_is_tty: Rc::clone(&is_not_tty),
        stderr_is_tty: is_not_tty,
        load_startup_state,
        load_startup_state_with_auth_mode,
        initialize_session_stores,
        load_skills: Rc::new(|_path, _authorities| Box::pin(std::future::ready(test_load_no_skills()))),
        tool_registry: trogonai_harness_tooling::Registry::new(),
        context_registry: test_no_context_registry(),
        process_queued_prompt: process,
        persist_yolo_acknowledgment: Rc::new(|| {
            Box::pin(unreachable_commit_attempt_scripted())
                as Pin<Box<dyn Future<Output = trogonai_harness_config::settings_store::CommitAttempt>>>
        }),
        discard_pristine_session,
        load_mcp_runtime: test_no_mcp_runtime(),
        clock,
        timer: Arc::new(FixedTimer::on(fixed_clock)),
        entropy: Arc::new(FixedEntropy::zeroed()),
        stdin_reader: Rc::new(std::cell::RefCell::new(
            Box::new(NoStandardInput) as Box<dyn trogonai_harness_host::standard_input::StandardInput>
        )),
        image_snapshot_private_dir: None,
        install_headless_interrupt: false,
        stdin_source: StdinSource::default(),
        tracer: Arc::new(Tracer::disabled()),
        cancel: CancelToken::new(),
        files: Arc::new(MemoryFileSystem::new()),
        environment: Arc::new(NoEnvironment),
        settings_store: None,
        host: trogonai_harness_host::Host::builder(
            trogonai_harness_host::Capabilities::current(),
            Arc::new(FixedClock::new()) as Arc<dyn Clock>,
            Arc::new(MemoryFileSystem::new()) as Arc<dyn trogonai_harness_host::fs::FileSystem>,
            Arc::new(transport) as Arc<dyn trogonai_harness_host::HttpTransport>,
            Arc::new(NoSecretStore) as Arc<dyn trogonai_harness_host::secrets::SecretStore>,
            Arc::new(NoUrlOpener) as Arc<dyn trogonai_harness_host::secrets::UrlOpener>,
        )
        .build(),
        pipeline_spawn: None,
        home: PathBuf::from("/tmp/trogonai-test"),
        home_dir: None,
        usage_ledger: None,
        mcp_seams: None,
        tool_home: None,
        subagent_provider: None,
        workspace_tools: None,
    }
}

/// The template every startup-state fixture below starts from.
///
/// Independently re-derives `trogonai_harness_agent::startup_state`'s own private
/// `default_state_for_test` helper: that helper lives in a `#[cfg(test)]`
/// module and is not reusable across a crate boundary.
fn base_state(default_agent_step_limit: MaxAgentSteps) -> StartupState {
    StartupState {
        saved_models: trogonai_harness_config::ModelPreferences::new(),
        service_tier: trogonai_harness_types::service_tier::ServiceTierSelection::default(),
        workspace_root: WorkspaceRoot::new("/tmp/trogonai-test").expect("a workspace root"),
        workspace_access: WorkspaceAccess::empty(false),
        credential: None,
        credential_onboarding_skipped: false,
        session_titles: true,
        stored_key_status: StoredKeyReadStatus::default(),
        active_provider: trogonai_harness_types::ProviderId::Gateway,
        configured_providers: trogonai_harness_config::Registry::default(),
        selected_model: String::new(),
        configured_model: String::new(),
        model_source: ConfigSource::default(),
        permission_mode: PermissionMode::default(),
        review_backend: trogonai_harness_config::ReviewBackend::GatewayChat(
            trogonai_harness_types::ModelId::new(trogonai_harness_config::DEFAULT_REVIEW_MODEL).unwrap(),
        ),
        yolo_acknowledged: false,
        permission_rules: PermissionRuleSet::default(),
        permission_rules_unreadable: false,
        agent_step_limit: default_agent_step_limit,
        subagent_step_limit: Default::default(),
        running_subagent_limit: Default::default(),
        subagent_worktrees: true,
        project_notes: false,
        session_history: false,
        notes_review: false,
        max_tool_result_bytes: trogonai_harness_tooling::limits::OutputLimit::DEFAULT,
        context_limits: Limits::default(),
        context_enabled: true,
        fast_mode: false,
        provider_routing: trogonai_harness_types::ProviderRouting::gateway_default(),
        slash_menu_categories: true,
        collapse_tool_calls: false,
        auto_upgrade: true,
        update_channel: trogonai_harness_types::channel::Channel::default(),
        startup_scrollback: true,
        prompt_history_enabled: true,
        prompt_history_store_allowed: true,
        config_diagnostics: Vec::new(),
        effort: trogonai_harness_types::config::ReasoningEffort::default(),
        first_call_tool_choice: ToolChoice::default(),
        statusline_context: false,
        statusline_session: false,
        statusline_workspace: false,
        statusline_plan: false,
        notification_turn_end: false,
        notification_attention_required: false,
        notification_max: false,
        theme: None,
        theme_monitor_enabled: false,
        skill_symlink_authorities: trogonai_harness_skills::SymlinkAuthorities::default(),
        language_servers: None,
        language_server_timings: Default::default(),
    }
}

/// Startup state with no credential selected, for tests of the missing-key path.
pub fn test_missing_key_startup(default_model: &str, default_agent_step_limit: MaxAgentSteps) -> StartupState {
    let mut state = base_state(default_agent_step_limit);
    state.selected_model = default_model.to_owned();
    state.context_enabled = false;
    state
}

/// Startup state with a gateway API key selected, for tests that need a credential.
pub fn test_present_key_startup(default_model: &str, default_agent_step_limit: MaxAgentSteps) -> StartupState {
    let mut state = base_state(default_agent_step_limit);
    state.credential = Some(SelectedCredential::new(
        Credential::new("key").expect("a non-empty credential"),
        CredentialSource::AiGatewayApiKey,
    ));
    state.selected_model = default_model.to_owned();
    state.context_enabled = true;
    state
}

/// A startup whose settings put the Codex route in front, signed in with a
/// subscription rather than a gateway key.
pub(crate) fn test_codex_subscription_startup(
    default_model: &str,
    default_agent_step_limit: MaxAgentSteps,
) -> StartupState {
    let mut state = base_state(default_agent_step_limit);
    let mut credential = SelectedCredential::new(
        Credential::new("codex-access-token").expect("a non-empty credential"),
        CredentialSource::ChatgptSubscription,
    );
    credential.account_id = Some("r-acct".to_owned());
    state.credential = Some(credential);
    state.active_provider = trogonai_harness_types::ProviderId::Codex;
    state.selected_model = default_model.to_owned();
    state.context_enabled = true;
    state
}

/// A startup whose settings put the Grok route in front, signed in with a
/// subscription rather than a gateway key.
pub(crate) fn test_grok_subscription_startup(
    default_model: &str,
    default_agent_step_limit: MaxAgentSteps,
) -> StartupState {
    let mut state = base_state(default_agent_step_limit);
    let mut credential = SelectedCredential::new(
        Credential::new("grok-access-token").expect("a non-empty credential"),
        CredentialSource::GrokSubscription,
    );
    credential.account_id = Some("r-acct".to_owned());
    state.credential = Some(credential);
    state.active_provider = trogonai_harness_types::ProviderId::Grok;
    state.selected_model = default_model.to_owned();
    state.context_enabled = true;
    state
}

pub(crate) fn test_missing_key_acknowledged_startup(
    default_model: &str,
    default_agent_step_limit: MaxAgentSteps,
) -> StartupState {
    let mut state = test_missing_key_startup(default_model, default_agent_step_limit);
    state.yolo_acknowledged = true;
    state
}

pub(crate) fn test_missing_key_diagnostic_startup(
    default_model: &str,
    default_agent_step_limit: MaxAgentSteps,
) -> StartupState {
    let mut state = test_missing_key_startup(default_model, default_agent_step_limit);
    state.config_diagnostics = vec![ConfigDiagnostic::new(
        ConfigLayer::User,
        ConfigDiagnosticCause::MalformedSettings,
    )];
    state
}

pub(crate) fn test_present_key_saved_startup(
    default_model: &str,
    default_agent_step_limit: MaxAgentSteps,
) -> StartupState {
    let mut state = test_present_key_startup(default_model, default_agent_step_limit);
    state.configured_model = default_model.to_owned();
    state
}

pub(crate) fn test_present_key_no_context_startup(
    default_model: &str,
    default_agent_step_limit: MaxAgentSteps,
) -> StartupState {
    let mut state = test_present_key_startup(default_model, default_agent_step_limit);
    state.context_enabled = false;
    state
}

pub(crate) fn test_present_key_truncated_skill_catalog_startup(
    default_model: &str,
    default_agent_step_limit: MaxAgentSteps,
) -> StartupState {
    let mut state = test_present_key_no_context_startup(default_model, default_agent_step_limit);
    state.context_limits.set(
        ContextLimitName::SkillCatalogBytes,
        Resolved {
            limit: trogonai_harness_config::context_limits::Limit::Bytes(0),
            source: LimitSource::CommandLine,
        },
    );
    state
}

pub(crate) fn test_load_no_skills() -> LoadedSkills {
    LoadedSkills::default()
}

pub(crate) fn test_load_truncated_skills_with_diagnostic() -> LoadedSkills {
    LoadedSkills {
        dir: PathBuf::from("/tmp"),
        skills: vec![Skill::new(
            SkillName::new("visible").expect("a valid skill name"),
            "visible skill".to_owned(),
            PathBuf::from("/tmp/visible/SKILL.md"),
            SkillSource::WorkspaceShared,
        )],
        diagnostics: vec![SkillDiagnostic::new(
            PathBuf::from("/tmp/bad-skill/SKILL.md"),
            SkillSource::WorkspaceShared,
            SkillDiagnosticScope::Candidate,
            SkillDiagnosticCause::InvalidMetadata(InvalidMetadataCause::MissingName),
        )],
    }
}

#[derive(Debug, Default)]
pub(crate) struct TestNoContextProvider;

#[async_trait]
impl trogonai_harness_agent::context_contract::ContextProvider for TestNoContextProvider {
    fn id(&self) -> &str {
        "test.no_context"
    }

    async fn gather_project_context(&self, _input: &InitialContextInput<'_>) -> ProviderContext {
        ProviderContext::default()
    }

    fn append_static(&self, _input: &StaticContextInput<'_>, _messages: &mut Vec<Message>) {}

    async fn append_transient(&self, _input: &TransientContextInput<'_>, _messages: &mut Vec<Message>) {}
}

pub(crate) fn test_no_context_registry() -> ContextRegistry {
    ContextRegistry::new(Arc::new(TestNoContextProvider))
}

/// A [`trogonai_harness_agent::context_contract::ContextProvider`] that counts how many
/// times its project context was gathered.
#[derive(Debug, Default)]
pub(crate) struct TestCountContextProvider {
    gather_calls: AtomicUsize,
}

impl TestCountContextProvider {
    #[must_use]
    pub(crate) fn calls(&self) -> usize {
        self.gather_calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl trogonai_harness_agent::context_contract::ContextProvider for TestCountContextProvider {
    fn id(&self) -> &str {
        "test.count_context"
    }

    async fn gather_project_context(&self, _input: &InitialContextInput<'_>) -> ProviderContext {
        self.gather_calls.fetch_add(1, Ordering::SeqCst);
        ProviderContext::default()
    }

    fn append_static(&self, _input: &StaticContextInput<'_>, _messages: &mut Vec<Message>) {}

    async fn append_transient(&self, _input: &TransientContextInput<'_>, _messages: &mut Vec<Message>) {}
}

/// Hands the caller the shared provider alongside its registry, so a test can read [`TestCountContextProvider::calls`] after exercising it.
#[must_use]
pub(crate) fn test_count_context_registry() -> (ContextRegistry, Arc<TestCountContextProvider>) {
    let provider = Arc::new(TestCountContextProvider::default());
    (
        ContextRegistry::new(
            Arc::clone(&provider) as Arc<dyn trogonai_harness_agent::context_contract::ContextProvider>
        ),
        provider,
    )
}

/// A [`trogonai_harness_agent::context_contract::ContextProvider`] whose gather can be
/// checked against an expected set of targets, and whose static/transient
/// output is recorded for a test to inspect afterward.
///
/// Interior state is `Mutex`/`Atomic*` rather than `Cell`/`RefCell`, because
/// [`trogonai_harness_agent::context_contract::ContextProvider`] is `Send + Sync`.
#[derive(Debug, Default)]
pub(crate) struct TestContextRegistryFixture {
    gather_calls: AtomicUsize,
    process_calls: AtomicUsize,
    expected_target_paths: Mutex<Vec<String>>,
    targets_match: AtomicBool,
    expected_static_context: Mutex<Option<String>>,
    expected_gather_calls: AtomicUsize,
    transient_permission_mode: Mutex<Option<PermissionMode>>,
}

impl TestContextRegistryFixture {
    /// Clears every recorded call and sets what the next gather is expected
    /// to see.
    pub(crate) fn reset(
        &self,
        expected_target_paths: &[&str],
        expected_static_context: Option<&str>,
        expected_gather_calls: usize,
    ) {
        self.gather_calls.store(0, Ordering::SeqCst);
        self.process_calls.store(0, Ordering::SeqCst);
        self.expected_gather_calls
            .store(expected_gather_calls, Ordering::SeqCst);
        *self.expected_target_paths.lock().expect("fixture mutex poisoned") =
            expected_target_paths.iter().map(|path| (*path).to_owned()).collect();
        self.targets_match.store(false, Ordering::SeqCst);
        *self.expected_static_context.lock().expect("fixture mutex poisoned") =
            expected_static_context.map(str::to_owned);
        *self.transient_permission_mode.lock().expect("fixture mutex poisoned") = None;
    }

    #[must_use]
    pub(crate) fn gather_calls(&self) -> usize {
        self.gather_calls.load(Ordering::SeqCst)
    }

    #[must_use]
    pub(crate) fn process_calls(&self) -> usize {
        self.process_calls.load(Ordering::SeqCst)
    }

    /// `ctx.tool_machine(..)` could not be called here in any case, by its own documented contract: no session is open until a turn opens one.
    #[must_use]
    pub(crate) fn process(self: &Arc<Self>) -> ProcessQueuedPromptFn<OfflineTransport> {
        let fixture = Arc::clone(self);
        Rc::new(move |ctx, sink, _lifecycle, _cfg, job| {
            let fixture = Arc::clone(&fixture);
            Box::pin(async move {
                fixture.process_calls.fetch_add(1, Ordering::SeqCst);
                assert!(
                    sink.is_none(),
                    "a headless ask has no semantic presentation to publish to"
                );
                let expected_gather_calls = fixture.expected_gather_calls.load(Ordering::SeqCst);
                assert_eq!(fixture.gather_calls(), expected_gather_calls);
                if expected_gather_calls > 0 {
                    assert!(fixture.targets_matched());
                }

                let expected_static_context = fixture
                    .expected_static_context
                    .lock()
                    .expect("fixture mutex poisoned")
                    .clone();
                if expected_static_context.is_some() {
                    let contribution = ctx
                        .context_snapshot
                        .contribution
                        .as_ref()
                        .expect("a gathered turn names the provider it gathered from");
                    assert_eq!(contribution.provider_id, "test.cli_context");
                    assert_eq!(job.context_snapshot.delivered_sources, ["/workspace/AGENTS.md"]);
                    assert_eq!(job.context_snapshot.evaluated_endpoints, ["/workspace"]);
                } else {
                    assert!(ctx.context_snapshot.contribution.is_none());
                    assert!(job.context_snapshot.delivered_sources.is_empty());
                    assert!(job.context_snapshot.evaluated_endpoints.is_empty());
                }
                assert_eq!(ctx.deps.context_registry.default_provider().id(), "test.cli_context");

                let mut messages: Vec<Message> = Vec::new();
                SurfaceContext::append_fixed(ctx, &mut messages).await;
                SurfaceContext::append_current(ctx, &mut messages).await;
                assert_eq!(fixture.transient_permission_mode(), Some(ctx.permission_mode));

                // This fixture configures no MCP server, so the fixed context
                // carries no server catalog: only the static context, when
                // gathered, then the transient context.
                let transient_index = if let Some(expected_static) = expected_static_context {
                    assert_eq!(messages.len(), 2);
                    assert_eq!(messages[0].content(), Some(expected_static.as_str()));
                    1
                } else {
                    assert_eq!(messages.len(), 1);
                    0
                };
                assert!(!messages.iter().any(|message| {
                    message
                        .content()
                        .is_some_and(|content| content.contains("<mcp_servers>"))
                }));
                assert_eq!(
                    messages[transient_index].content(),
                    Some(TEST_REGISTRY_TRANSIENT_CONTEXT)
                );

                test_push_assistant_text(ctx, "assistant text").await;
                Ok(())
            })
        })
    }

    #[must_use]
    pub(crate) fn targets_matched(&self) -> bool {
        self.targets_match.load(Ordering::SeqCst)
    }

    #[must_use]
    pub(crate) fn transient_permission_mode(&self) -> Option<PermissionMode> {
        *self.transient_permission_mode.lock().expect("fixture mutex poisoned")
    }
}

#[async_trait]
impl trogonai_harness_agent::context_contract::ContextProvider for TestContextRegistryFixture {
    fn id(&self) -> &str {
        "test.cli_context"
    }

    async fn gather_project_context(&self, input: &InitialContextInput<'_>) -> ProviderContext {
        self.gather_calls.fetch_add(1, Ordering::SeqCst);
        let expected = self.expected_target_paths.lock().expect("fixture mutex poisoned");
        let matches = input.targets.len() == expected.len()
            && input
                .targets
                .iter()
                .zip(expected.iter())
                .all(|(target, expected_path)| {
                    matches!(target.kind, TargetEntryKind::File) && &target.path == expected_path
                });
        self.targets_match.store(matches, Ordering::SeqCst);
        ProviderContext {
            rule_reports: Vec::new(),
            unavailable_sources: Vec::new(),
            source_stamps: vec![trogonai_harness_types::context_note::ContextSourceStamp {
                source: "/workspace/AGENTS.md".to_owned(),
                revision: trogonai_harness_types::hash::ContentHash::of(TEST_REGISTRY_STATIC_CONTEXT.as_bytes()),
            }],
            content: Some(TEST_REGISTRY_STATIC_CONTEXT.to_owned()),
            delivered_sources: vec!["/workspace/AGENTS.md".to_owned()],
            evaluated_endpoints: vec!["/workspace".to_owned()],
            notices: Vec::new(),
            delivery: None,
        }
    }

    fn append_static(&self, input: &StaticContextInput<'_>, messages: &mut Vec<Message>) {
        if !input.project_context.is_empty() {
            messages.push(Message::system(input.project_context));
        }
    }

    async fn append_transient(&self, input: &TransientContextInput<'_>, messages: &mut Vec<Message>) {
        *self.transient_permission_mode.lock().expect("fixture mutex poisoned") = Some(input.permission_mode);
        messages.push(Message::system(TEST_REGISTRY_TRANSIENT_CONTEXT));
    }
}

/// Hands the caller the shared fixture alongside its registry, so a test can call [`TestContextRegistryFixture::reset`] and inspect its recorded calls afterward.
#[must_use]
pub(crate) fn test_cli_context_registry() -> (ContextRegistry, Arc<TestContextRegistryFixture>) {
    let fixture = Arc::new(TestContextRegistryFixture::default());
    (
        ContextRegistry::new(Arc::clone(&fixture) as Arc<dyn trogonai_harness_agent::context_contract::ContextProvider>),
        fixture,
    )
}

pub(crate) fn test_permission_rule_set(permission: &str, pattern: &str, action: PermissionAction) -> PermissionRuleSet {
    PermissionRuleSet::new(vec![PermissionRule::new(permission, pattern, action)])
}

/// A future that never actually resolves: only [`Pin<Box<..>>`]'s type is
/// needed to satisfy an unexercised `RunDeps` seam, and it must never be
/// polled.
async fn unreachable_commit_attempt() -> trogonai_harness_config::settings_store::CommitAttempt {
    unreachable!("test_prompt_run_deps leaves persist_yolo_acknowledgment unexercised")
}

async fn unreachable_pristine_discard(_session: NativeWritableSession) -> PristineDiscardDisposition {
    unreachable!("test_prompt_run_deps leaves discard_pristine_session unexercised")
}

#[must_use]
pub(crate) fn test_count_image_preflight_startup() -> (LoadStartupStateFn, Rc<Cell<usize>>) {
    let calls = Rc::new(Cell::new(0usize));
    let counter = Rc::clone(&calls);
    let load: LoadStartupStateFn = Rc::new(move |default_model, default_agent_step_limit, _run| {
        counter.set(counter.get() + 1);
        Ok(test_present_key_startup(default_model, default_agent_step_limit))
    });
    (load, calls)
}

pub(crate) async fn test_push_assistant_text<T: trogonai_harness_host::HttpTransport + Clone + 'static>(
    ctx: &AskContext<'_, T>,
    text: &str,
) {
    ctx.push_text(TextEmission::AssistantSource(text.to_owned())).await;
    ctx.push_text(TextEmission::AssistantRendered(text.to_owned())).await;
}

/// A queued-prompt runner that checks it runs headless in the `ask` scope and writes fixed assistant text.
#[must_use]
pub fn test_process_queued_prompt() -> ProcessQueuedPromptFn<OfflineTransport> {
    Rc::new(|ctx, sink, lifecycle, _cfg, _job| {
        Box::pin(async move {
            assert!(
                sink.is_none(),
                "a headless ask has no semantic presentation to publish to"
            );
            assert_eq!(lifecycle.scope().kind(), ScopeKind::Ask);
            assert_eq!(lifecycle.scope().workspace_root(), Path::new("/tmp/trogonai-test"));
            test_push_assistant_text(ctx, "assistant text").await;
            Ok(())
        })
    })
}

#[must_use]
pub(crate) fn test_process_queued_prompt_recovery_lifecycle() -> ProcessQueuedPromptFn<OfflineTransport> {
    Rc::new(|ctx, sink, lifecycle, _cfg, _job| {
        Box::pin(async move {
            assert!(
                sink.is_none(),
                "a headless ask has no semantic presentation to publish to"
            );
            assert_eq!(lifecycle.scope().kind(), ScopeKind::Ask);
            ctx.push_route_recovery_status(RouteRecoveryStatus::new(RouteRecoveryKind::AutoRetry(RetryProgress {
                attempt: Attempt::new(1, 10),
                cause: ModelRecoveryCause::NetworkInterrupted,
                action: ModelRecoveryAction::WaitingForConnectivity,
                delay: Duration::ZERO,
                deadline: None,
                diagnostic: None,
            })))
            .await;
            ctx.clear_route_recovery_status();
            test_push_assistant_text(ctx, "assistant text").await;
            Ok(())
        })
    })
}

#[must_use]
pub(crate) fn test_process_queued_prompt_retry_admission_failure() -> ProcessQueuedPromptFn<OfflineTransport> {
    Rc::new(|ctx, sink, _lifecycle, _cfg, _job| {
        Box::pin(async move {
            assert!(
                sink.is_none(),
                "a headless ask has no semantic presentation to publish to"
            );
            ctx.push_route_recovery_status(RouteRecoveryStatus::new(RouteRecoveryKind::AutoRetry(RetryProgress {
                attempt: Attempt::new(1, 2),
                cause: ModelRecoveryCause::NetworkInterrupted,
                action: ModelRecoveryAction::WaitingForConnectivity,
                delay: Duration::from_secs(4),
                deadline: None,
                diagnostic: None,
            })))
            .await;
            ctx.push_route_recovery_status(RouteRecoveryStatus::new(RouteRecoveryKind::TerminalProviderError(
                trogonai_harness_types::PausedRecovery {
                    attempt: Attempt::new(1, 2),
                    cause: ModelRecoveryCause::NetworkInterrupted,
                    action: None,
                    diagnostic: Some(trogonai_harness_types::ModelFailureDiagnostic::new(
                        "TestProviderSerializationFailed",
                    )),
                },
            )))
            .await;
            Err(run::ProcessQueuedPromptError {
                message: "TestProviderSerializationFailed".to_owned(),
            })
        })
    })
}

#[must_use]
pub(crate) fn test_process_queued_prompt_partial_then_read_failed() -> ProcessQueuedPromptFn<OfflineTransport> {
    Rc::new(|ctx, sink, _lifecycle, _cfg, _job| {
        Box::pin(async move {
            assert!(
                sink.is_none(),
                "a headless ask has no semantic presentation to publish to"
            );
            test_push_assistant_text(ctx, "partial ").await;
            test_push_assistant_text(ctx, "r\u{e9}sum\u{e9}").await;
            Err(run::ProcessQueuedPromptError {
                message: "ReadFailed".to_owned(),
            })
        })
    })
}

#[must_use]
pub(crate) fn test_process_queued_prompt_repeats_skill_diagnostic() -> ProcessQueuedPromptFn<OfflineTransport> {
    let inner = test_process_queued_prompt();
    Rc::new(move |ctx, sink, lifecycle, cfg, job| {
        let inner = Rc::clone(&inner);
        Box::pin(async move {
            let diagnostics = [SkillDiagnostic::new(
                PathBuf::from("/tmp/bad-skill/SKILL.md"),
                SkillSource::WorkspaceShared,
                SkillDiagnosticScope::Candidate,
                SkillDiagnosticCause::InvalidMetadata(InvalidMetadataCause::MissingName),
            )];
            if let Some(notice) = trogonai_harness_skills::diagnostic::diagnostic_summary(&diagnostics, None) {
                ctx.push_context_notice(&notice).await;
            }
            inner(ctx, sink, lifecycle, cfg, job).await
        })
    })
}

/// `ctx.tool_machine(..)` is not called here for the same reason it is not called anywhere before a turn's session is open: it panics, by its own documented contract.
///
/// Its five `ctx.web_search_runtime.*` assertions (`worker_model`, `gateway_retry_count`, `gateway_chat_url` and the provider identity) have no counterpart either: [`trogonai_harness_tooling::WebSearchRuntime`] holds a provider, a tracer, a policy and a recorder, and nothing else, which is the already-recorded consequence of a search runtime taking its route from the provider handed to it rather than re-deriving one from gateway settings.
#[must_use]
pub(crate) fn test_process_queued_prompt_checks_timeout() -> ProcessQueuedPromptFn<OfflineTransport> {
    Rc::new(|ctx, sink, _lifecycle, _cfg, _job| {
        Box::pin(async move {
            assert!(
                sink.is_none(),
                "a headless ask has no semantic presentation to publish to"
            );
            assert_eq!(ctx.command_timeout_ms, Some(1000));
            test_push_assistant_text(ctx, "assistant text").await;
            Ok(())
        })
    })
}

/// So `terminal` is absent rather than advertised, the provider-form `gateway.perplexity_search` declaration is absent because the `web_search` that carries it is, and `custom_tool_guidance` is empty rather than `web_search`'s description because `web_search` and `web_fetch` are the only two tools that contribute any and neither is in the shipped registry. Asserting that is what keeps the difference visible: the day `ask` assembles its runtime tools, these three assertions fail and say so.
///
/// `run_command` is absent in both, for the same reason in both: no tool
/// answers to that name.
#[must_use]
pub(crate) fn test_process_queued_prompt_checks_real_tools() -> ProcessQueuedPromptFn<OfflineTransport> {
    Rc::new(|ctx, sink, _lifecycle, cfg, _job| {
        Box::pin(async move {
            assert!(
                sink.is_none(),
                "a headless ask has no semantic presentation to publish to"
            );
            assert_eq!(ctx.mode_id, "inspect");
            assert_ne!(cfg.advertised_tools_json, "[]");
            assert!(cfg.advertised_tools_json.contains("\"name\":\"read_file\""));
            assert!(!cfg.advertised_tools_json.contains("\"name\":\"run_command\""));
            assert!(!cfg.advertised_tools_json.contains("\"name\":\"terminal\""));
            assert!(!cfg.advertised_tools_json.contains("\"name\":\"web_search\""));
            assert!(!cfg.advertised_tools_json.contains("gateway.perplexity_search"));
            for held_back in ["memory", "semantic_search", "open_file"] {
                assert!(
                    !cfg.advertised_tools_json.contains(&format!("\"name\":\"{held_back}\"")),
                    "an unattended run does not offer {held_back}"
                );
                assert!(
                    cfg.preamble.custom_tool_guidance.contains(&format!("`{held_back}`")),
                    "the model is told {held_back} is not offered"
                );
            }
            assert_eq!(cfg.preamble.model_overlay.as_deref(), Some("test model overlay"));
            test_push_assistant_text(ctx, "assistant text").await;
            Ok(())
        })
    })
}

/// Asserts that `--tools all` offers the tools an unattended run holds back, and says nothing about them.
#[must_use]
pub(crate) fn test_process_queued_prompt_checks_every_tool_is_offered() -> ProcessQueuedPromptFn<OfflineTransport> {
    Rc::new(|ctx, _sink, _lifecycle, cfg, _job| {
        Box::pin(async move {
            for name in ["memory", "semantic_search", "open_file", "read_file"] {
                assert!(
                    cfg.advertised_tools_json.contains(&format!("\"name\":\"{name}\"")),
                    "--tools all offers {name}"
                );
            }
            assert_eq!(cfg.preamble.custom_tool_guidance, "");
            test_push_assistant_text(ctx, "assistant text").await;
            Ok(())
        })
    })
}

#[must_use]
pub(crate) fn test_process_queued_prompt_checks_injected_tool_set() -> ProcessQueuedPromptFn<OfflineTransport> {
    Rc::new(|ctx, sink, _lifecycle, cfg, _job| {
        Box::pin(async move {
            assert!(
                sink.is_none(),
                "a headless ask has no semantic presentation to publish to"
            );
            assert!(cfg.advertised_tools_json.contains("\"name\":\"read_file\""));
            assert!(!cfg.advertised_tools_json.contains("\"name\":\"run_command\""));
            assert_eq!(cfg.preamble.custom_tool_guidance, "");
            let registry = ctx.tool_registry();
            assert!(
                registry
                    .get(&ToolName::new("read_file").expect("valid tool name"))
                    .is_some()
            );
            assert!(
                registry
                    .get(&ToolName::new("run_command").expect("valid tool name"))
                    .is_none()
            );
            test_push_assistant_text(ctx, "assistant text").await;
            Ok(())
        })
    })
}

#[must_use]
pub(crate) fn test_process_queued_prompt_http_413() -> ProcessQueuedPromptFn<OfflineTransport> {
    Rc::new(|ctx, sink, _lifecycle, _cfg, _job| {
        Box::pin(async move {
            assert!(
                sink.is_none(),
                "a headless ask has no semantic presentation to publish to"
            );
            ctx.push_http_error(
                HttpStatus::new(413),
                "provider payload rejected\n\nprompt_too_long=true\nProvider rejected the prompt as too large. Latest local tool evidence remains in session history/result handles; no local tool actions were replayed.",
                None,
            );
            Ok(())
        })
    })
}

/// The detail is the provider's own JSON body verbatim, which is what makes the driving test
/// able to check that no raw JSON reaches a person.
#[must_use]
pub(crate) fn test_process_queued_prompt_restricted_provider() -> ProcessQueuedPromptFn<OfflineTransport> {
    Rc::new(|ctx, sink, _lifecycle, _cfg, _job| {
        Box::pin(async move {
            assert!(
                sink.is_none(),
                "a headless ask has no semantic presentation to publish to"
            );
            ctx.push_http_error(
                HttpStatus::new(403),
                "{\"error\":{\"message\":\"Your team has restricted access to this provider. Contact the owner of the account for more details. Providers considered: wafer\",\"type\":\"no_providers_available\",\"param\":{\"name\":\"RestrictedProvidersError\",\"message\":\"Your team has restricted access to this provider. Contact the owner of the account for more details. Providers considered: wafer\"}},\"providerMetadata\":{\"gateway\":{\"routing\":{}}}}",
                None,
            );
            Ok(())
        })
    })
}

#[must_use]
pub(crate) fn test_process_queued_prompt_unauthorized() -> ProcessQueuedPromptFn<OfflineTransport> {
    Rc::new(|ctx, sink, _lifecycle, _cfg, job| {
        Box::pin(async move {
            assert!(
                sink.is_none(),
                "a headless ask has no semantic presentation to publish to"
            );
            ctx.push_http_error(
                HttpStatus::new(401),
                "provider rejected r-secret01 body",
                job.route.credential_source,
            );
            Ok(())
        })
    })
}

#[must_use]
pub(crate) fn test_process_queued_prompt_unauthorized_then_history() -> ProcessQueuedPromptFn<OfflineTransport> {
    let inner = test_process_queued_prompt_unauthorized();
    Rc::new(move |ctx, sink, lifecycle, cfg, job| {
        let inner = Rc::clone(&inner);
        Box::pin(async move {
            let prompt = job.prompt.clone();
            inner(ctx, sink, lifecycle, cfg, job).await?;
            ctx.propagate_history_turn(AssistantHistoryTurn::new(UserTurn::new(prompt), "retained response").into())
                .await
                .map_err(|error| run::ProcessQueuedPromptError {
                    message: error.to_string(),
                })
        })
    })
}

#[must_use]
pub(crate) fn test_process_queued_prompt_tool_then_unauthorized() -> ProcessQueuedPromptFn<OfflineTransport> {
    let inner = test_process_queued_prompt_unauthorized();
    Rc::new(move |ctx, sink, lifecycle, cfg, job| {
        let inner = Rc::clone(&inner);
        Box::pin(async move {
            ToolLifecycleSink::push(
                ctx,
                ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
                    id: ToolLifecycleId::new(job.turn_id, ToolCallId::new("r-read").expect("valid call id")),
                    presentation_group: None,
                    reconciles: None,
                    tool_name: ToolName::new("read_file").expect("valid tool name"),
                    activity_kind: ToolActivityKind::Read,
                    arguments_json: None,
                    place_after_current_transcript: false,
                    resolved_display_target: None,
                }),
            )
            .map_err(|error| run::ProcessQueuedPromptError {
                message: error.to_string(),
            })?;
            inner(ctx, sink, lifecycle, cfg, job).await
        })
    })
}

#[must_use]
pub(crate) fn test_process_queued_prompt_unauthorized_then_error() -> ProcessQueuedPromptFn<OfflineTransport> {
    let inner = test_process_queued_prompt_unauthorized();
    Rc::new(move |ctx, sink, lifecycle, cfg, job| {
        let inner = Rc::clone(&inner);
        Box::pin(async move {
            inner(ctx, sink, lifecycle, cfg, job).await?;
            Err(run::ProcessQueuedPromptError {
                message: "InjectedPromptFailure".to_owned(),
            })
        })
    })
}

#[must_use]
pub(crate) fn test_process_queued_prompt_checks_image_authority() -> ProcessQueuedPromptFn<OfflineTransport> {
    let inner = test_process_queued_prompt();
    Rc::new(move |ctx, sink, lifecycle, cfg, job| {
        let inner = Rc::clone(&inner);
        Box::pin(async move {
            assert_eq!(job.images.len(), 1);
            assert_eq!(job.images[0].id, 1);
            assert_eq!(job.authorized_image_catalog.len(), 1);
            let authorized = job.authorized_image_catalog.attachments();
            assert_eq!(authorized[0].id, 1);
            assert_eq!(job.images[0].path, authorized[0].path);
            inner(ctx, sink, lifecycle, cfg, job).await
        })
    })
}

#[must_use]
pub(crate) fn test_process_queued_prompt_captures_no_save_snapshot()
-> (ProcessQueuedPromptFn<OfflineTransport>, Rc<RefCell<Option<String>>>) {
    let captured = Rc::new(RefCell::new(None));
    let sink = Rc::clone(&captured);
    let inner = test_process_queued_prompt_checks_image_authority();
    let process: ProcessQueuedPromptFn<OfflineTransport> = Rc::new(move |ctx, presentation, lifecycle, cfg, job| {
        let inner = Rc::clone(&inner);
        let sink = Rc::clone(&sink);
        Box::pin(async move {
            assert_eq!(job.images.len(), 1);
            *sink.borrow_mut() = Some(
                job.images[0]
                    .snapshot_path
                    .clone()
                    .expect("a captured image was snapshotted somewhere"),
            );
            inner(ctx, presentation, lifecycle, cfg, job).await
        })
    });
    (process, captured)
}

#[must_use]
pub(crate) fn test_count_image_preflight_process(
    process: ProcessQueuedPromptFn<OfflineTransport>,
) -> (ProcessQueuedPromptFn<OfflineTransport>, Rc<Cell<usize>>) {
    let calls = Rc::new(Cell::new(0usize));
    let counter = Rc::clone(&calls);
    let wrapped: ProcessQueuedPromptFn<OfflineTransport> = Rc::new(move |ctx, sink, lifecycle, cfg, job| {
        counter.set(counter.get() + 1);
        process(ctx, sink, lifecycle, cfg, job)
    });
    (wrapped, calls)
}

#[must_use]
pub(crate) fn test_skip_session_stores() -> InitializeSessionStoresFn<OfflineTransport> {
    Rc::new(|_ctx| Box::pin(std::future::ready(Ok(()))))
}

#[must_use]
pub(crate) fn test_fail_session_stores() -> InitializeSessionStoresFn<OfflineTransport> {
    Rc::new(|_ctx| {
        Box::pin(std::future::ready(Err(run::InitializeSessionStoresError {
            message: "InvalidSessionFormat".to_owned(),
        })))
    })
}

/// The message is the name `run::ONE_OFF_SESSION_NOT_RESUMABLE` spells, which is what production's own seam writes for this refusal and what `run_with_deps` tests against.
#[must_use]
pub(crate) fn test_deny_one_off_session_stores() -> InitializeSessionStoresFn<OfflineTransport> {
    Rc::new(|_ctx| {
        Box::pin(std::future::ready(Err(run::InitializeSessionStoresError {
            message: run::ONE_OFF_SESSION_NOT_RESUMABLE.to_owned(),
        })))
    })
}

#[must_use]
pub(crate) fn test_count_session_stores() -> (InitializeSessionStoresFn<OfflineTransport>, Rc<Cell<usize>>) {
    let calls = Rc::new(Cell::new(0usize));
    let counter = Rc::clone(&calls);
    let init: InitializeSessionStoresFn<OfflineTransport> = Rc::new(move |_ctx| {
        counter.set(counter.get() + 1);
        Box::pin(std::future::ready(Ok(())))
    });
    (init, calls)
}

/// Points `deps` at a fresh in-memory home and restores the real
/// `initialize_session_stores`, handing back the directory the run writes
/// under.
pub(crate) fn test_save_under_memory_home<T: trogonai_harness_host::HttpTransport + Clone + 'static>(
    deps: &mut run::RunDeps<T>,
) -> Arc<dyn PrivateDirHandle> {
    let home: Arc<dyn PrivateDirHandle> = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR);
    deps.home_dir = Some(Arc::clone(&home));
    deps.initialize_session_stores = Rc::new(|ctx| Box::pin(ctx.initialize_session_stores()));
    home
}

#[must_use]
pub(crate) fn test_ask_durable_state(workspace: &str, id: &str) -> trogonai_harness_session::DurableSessionState {
    let mut state = trogonai_harness_session::DurableSessionState::new(
        trogonai_harness_types::SessionId::new(id).expect("a session id"),
        trogonai_harness_session::layout::WorkspaceRoot::new(workspace).expect("an absolute workspace root"),
        trogonai_harness_types::UnixMillis::new(1),
        trogonai_harness_session::DurableSessionPreferences::new(
            trogonai_harness_types::ModelId::new("model").expect("a model name"),
        ),
    );
    state.conversation_language =
        trogonai_harness_types::config::ConversationLanguage::new("en").expect("a language tag");
    state
}

/// A [`DiscardPristineSessionFn`] double that records how many times it ran
/// and whether the borrows an [`AskContext`] holds onto a live session were
/// detached before it ran.
#[derive(Debug)]
pub(crate) struct DiscardProbe {
    disposition: PristineDiscardDisposition,
    calls: AtomicUsize,
    borrowers_detached: AtomicBool,
}

impl DiscardProbe {
    #[must_use]
    pub fn new(disposition: PristineDiscardDisposition) -> Arc<Self> {
        Arc::new(Self {
            disposition,
            calls: AtomicUsize::new(0),
            borrowers_detached: AtomicBool::new(false),
        })
    }

    #[must_use]
    pub(crate) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    #[must_use]
    pub(crate) fn borrowers_detached(&self) -> bool {
        self.borrowers_detached.load(Ordering::SeqCst)
    }

    /// A [`DiscardPristineSessionFn`] closure over this probe.
    #[must_use]
    pub(crate) fn discard_pristine_session_fn(self: &Arc<Self>) -> DiscardPristineSessionFn<OfflineTransport> {
        let probe = Arc::clone(self);
        Rc::new(move |ctx: &AskContext<'_, OfflineTransport>, session| {
            probe.calls.fetch_add(1, Ordering::SeqCst);
            let detached = ctx
                .writable
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_none()
                && ctx.subagent_host.is_none()
                && ctx
                    .session
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .web_fetch_artifact_store()
                    .is_none();
            probe.borrowers_detached.store(detached, Ordering::SeqCst);
            drop(session);
            Box::pin(std::future::ready(probe.disposition)) as Pin<Box<dyn Future<Output = PristineDiscardDisposition>>>
        })
    }
}

/// Asserts an [`AskContext`] holds nothing a session store would have handed
/// it.
pub(crate) fn expect_ask_session_stores_unavailable<T: trogonai_harness_host::HttpTransport + Clone + 'static>(
    ctx: &AskContext<'_, T>,
) {
    assert!(ctx.store.is_none(), "no store was opened");
    assert!(
        ctx.writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_none(),
        "no session was started"
    );
    assert!(ctx.subagent_host.is_none(), "no subagent host was stood up");
}

/// A [`RunDeps`] built for `trogonai-agent ask`'s own tests.
#[must_use]
pub(crate) fn test_prompt_run_deps(
    load_startup_state: LoadStartupStateFn,
    process: ProcessQueuedPromptFn<OfflineTransport>,
) -> RunDeps<OfflineTransport> {
    // One `FixedClock`, shared with the timer below: `FixedTimer::sleep`
    // only advances the clock it was built on (`trogonai_harness_host/src/memory.rs`), so
    // two separate `FixedClock::new()` instances here leave a retry loop
    // reading a deadline off a clock its own sleeps never move, turning a
    // bounded wait into an unbounded spin.
    let fixed_clock = FixedClock::new();
    let clock: Arc<dyn Clock> = Arc::new(fixed_clock.clone());
    let write_stdout: WriteFn = Arc::new(|_text| Ok(()));
    let write_stderr: WriteFn = Arc::new(|_text| Ok(()));
    let write_permission_prompt: WritePermissionPromptFn =
        Rc::new(|_text| Ok(PermissionPromptAvailability::Unavailable));
    let read_permission_approval: ReadPermissionApprovalFn =
        Rc::new(|| Box::pin(async { Ok(PermissionApprovalPromptResult::Unavailable) }));
    let is_not_tty: IsTtyFn = Rc::new(|| false);
    let load_startup_state_with_auth_mode = Rc::clone(&load_startup_state);

    RunDeps {
        write_stdout,
        write_stderr,
        write_permission_prompt,
        read_permission_approval,
        stdin_is_tty: Rc::clone(&is_not_tty),
        stdout_is_tty: Rc::clone(&is_not_tty),
        stderr_is_tty: is_not_tty,
        load_startup_state,
        load_startup_state_with_auth_mode,
        initialize_session_stores: test_skip_session_stores(),
        load_skills: Rc::new(|_path, _authorities| Box::pin(std::future::ready(test_load_no_skills()))),
        tool_registry: trogonai_harness_tooling::Registry::new(),
        context_registry: test_no_context_registry(),
        process_queued_prompt: process,
        persist_yolo_acknowledgment: Rc::new(|| {
            Box::pin(unreachable_commit_attempt())
                as Pin<Box<dyn Future<Output = trogonai_harness_config::settings_store::CommitAttempt>>>
        }),
        discard_pristine_session: Rc::new(|_ctx: &AskContext<'_, OfflineTransport>, session| {
            Box::pin(unreachable_pristine_discard(session)) as Pin<Box<dyn Future<Output = PristineDiscardDisposition>>>
        }),
        load_mcp_runtime: test_no_mcp_runtime(),
        clock,
        timer: Arc::new(FixedTimer::on(fixed_clock)),
        entropy: Arc::new(FixedEntropy::zeroed()),
        stdin_reader: Rc::new(std::cell::RefCell::new(
            Box::new(NoStandardInput) as Box<dyn trogonai_harness_host::standard_input::StandardInput>
        )),
        image_snapshot_private_dir: None,
        install_headless_interrupt: false,
        stdin_source: StdinSource::default(),
        tracer: Arc::new(Tracer::disabled()),
        cancel: CancelToken::new(),
        files: Arc::new(MemoryFileSystem::new()),
        environment: Arc::new(NoEnvironment),
        settings_store: None,
        host: trogonai_harness_host::Host::builder(
            trogonai_harness_host::Capabilities::current(),
            Arc::new(FixedClock::new()) as Arc<dyn Clock>,
            Arc::new(MemoryFileSystem::new()) as Arc<dyn trogonai_harness_host::fs::FileSystem>,
            Arc::new(OfflineTransport) as Arc<dyn trogonai_harness_host::HttpTransport>,
            Arc::new(NoSecretStore) as Arc<dyn trogonai_harness_host::secrets::SecretStore>,
            Arc::new(NoUrlOpener) as Arc<dyn trogonai_harness_host::secrets::UrlOpener>,
        )
        .build(),
        pipeline_spawn: None,
        home: PathBuf::from("/tmp/trogonai-test"),
        home_dir: None,
        usage_ledger: None,
        mcp_seams: None,
        tool_home: None,
        subagent_provider: None,
        workspace_tools: None,
    }
}

/// A [`RunDeps`] built for `trogonai-agent ask`'s own tests, with `process_queued_prompt`
/// overridden.
#[must_use]
pub fn test_prompt_run_deps_with_process(
    process: ProcessQueuedPromptFn<OfflineTransport>,
) -> RunDeps<OfflineTransport> {
    let load_startup_state: LoadStartupStateFn = Rc::new(|default_model, default_agent_step_limit, _run| {
        Ok(test_present_key_startup(default_model, default_agent_step_limit))
    });
    test_prompt_run_deps(load_startup_state, process)
}

#[must_use]
pub(crate) fn test_process_queued_prompt_raises_sigint_and_succeeds() -> ProcessQueuedPromptFn<OfflineTransport> {
    let inner = test_process_queued_prompt();
    Rc::new(move |ctx, sink, lifecycle, cfg, job| {
        request_test_headless_interrupt();
        inner(ctx, sink, lifecycle, cfg, job)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartupCancellationStage {
    AfterStartupState,
    DuringSessionInitialization,
    DuringContextGather,
    DuringMcpLoad,
}

/// That flag is process-wide here for the same reason it is there, so the tests that set it take [`headless_interrupt::lock_process_signal_state`] in turn.
pub(crate) fn request_test_headless_interrupt() {
    run::headless_interrupt::request_test_interrupt();
}

/// Every startup hook a cancellation test needs, counting its own calls and
/// requesting a headless interrupt from whichever one its stage names.
///
/// This is also the [`trogonai_harness_agent::context_contract::ContextProvider`] its own
/// [`Self::context_registry`] hands back, which is why the counters are
/// `Atomic*` rather than `Cell`: a provider is `Send + Sync`.
#[derive(Debug)]
pub(crate) struct TestStartupCancellationFixture {
    stage: StartupCancellationStage,
    session_calls: AtomicUsize,
    gather_calls: AtomicUsize,
    mcp_calls: AtomicUsize,
    process_calls: AtomicUsize,
}

impl TestStartupCancellationFixture {
    #[must_use]
    pub fn new(stage: StartupCancellationStage) -> Arc<Self> {
        Arc::new(Self {
            stage,
            session_calls: AtomicUsize::new(0),
            gather_calls: AtomicUsize::new(0),
            mcp_calls: AtomicUsize::new(0),
            process_calls: AtomicUsize::new(0),
        })
    }

    fn interrupt_at(&self, stage: StartupCancellationStage) {
        if self.stage == stage {
            request_test_headless_interrupt();
        }
    }

    /// The registry whose one provider is this fixture.
    #[must_use]
    pub(crate) fn context_registry(self: &Arc<Self>) -> ContextRegistry {
        ContextRegistry::new(Arc::clone(self) as Arc<dyn trogonai_harness_agent::context_contract::ContextProvider>)
    }

    #[must_use]
    pub(crate) fn load_startup_state(self: &Arc<Self>) -> LoadStartupStateFn {
        let fixture = Arc::clone(self);
        Rc::new(move |default_model, default_agent_step_limit, _run| {
            let state = test_present_key_startup(default_model, default_agent_step_limit);
            fixture.interrupt_at(StartupCancellationStage::AfterStartupState);
            Ok(state)
        })
    }

    #[must_use]
    pub(crate) fn initialize_session_stores(self: &Arc<Self>) -> InitializeSessionStoresFn<OfflineTransport> {
        let fixture = Arc::clone(self);
        Rc::new(move |_ctx| {
            fixture.session_calls.fetch_add(1, Ordering::SeqCst);
            fixture.interrupt_at(StartupCancellationStage::DuringSessionInitialization);
            Box::pin(std::future::ready(Ok(())))
        })
    }

    #[must_use]
    pub(crate) fn load_mcp_runtime(self: &Arc<Self>) -> LoadMcpRuntimeFn {
        let fixture = Arc::clone(self);
        Arc::new(move |_capabilities| {
            fixture.mcp_calls.fetch_add(1, Ordering::SeqCst);
            fixture.interrupt_at(StartupCancellationStage::DuringMcpLoad);
            Ok(None)
        })
    }

    #[must_use]
    pub(crate) fn process(self: &Arc<Self>) -> ProcessQueuedPromptFn<OfflineTransport> {
        let fixture = Arc::clone(self);
        let inner = test_process_queued_prompt();
        Rc::new(move |ctx, sink, lifecycle, cfg, job| {
            fixture.process_calls.fetch_add(1, Ordering::SeqCst);
            inner(ctx, sink, lifecycle, cfg, job)
        })
    }

    #[must_use]
    pub(crate) fn session_calls(&self) -> usize {
        self.session_calls.load(Ordering::SeqCst)
    }

    #[must_use]
    pub(crate) fn gather_calls(&self) -> usize {
        self.gather_calls.load(Ordering::SeqCst)
    }

    #[must_use]
    pub(crate) fn mcp_calls(&self) -> usize {
        self.mcp_calls.load(Ordering::SeqCst)
    }

    #[must_use]
    pub(crate) fn process_calls(&self) -> usize {
        self.process_calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl trogonai_harness_agent::context_contract::ContextProvider for TestStartupCancellationFixture {
    fn id(&self) -> &str {
        "test.startup_cancellation"
    }

    async fn gather_project_context(&self, _input: &InitialContextInput<'_>) -> ProviderContext {
        self.gather_calls.fetch_add(1, Ordering::SeqCst);
        self.interrupt_at(StartupCancellationStage::DuringContextGather);
        ProviderContext::default()
    }

    fn append_static(&self, _input: &StaticContextInput<'_>, _messages: &mut Vec<Message>) {}

    async fn append_transient(&self, _input: &TransientContextInput<'_>, _messages: &mut Vec<Message>) {}
}

/// The shipped registry with the real file-tool components serving all ten
/// file tools, admitted to `root` and reading and writing through `files`.
///
/// The file tools have no native implementation, so a test that needs the
/// registry production builds gets them the way production does: from the
/// components.
#[cfg(test)]
pub(crate) fn shipped_registry_over(
    managed_skills: &str,
    root: &str,
    files: &Arc<trogonai_harness_host::memory::MemoryFileSystem>,
) -> trogonai_harness_tooling::Registry {
    let mut registry = trogonai_harness_tools::builtin_tools::builtin_registry(managed_skills);
    assert!(
        trogonai_harness_tool_roles::test_components::register_file_tools(
            &mut registry,
            &trogonai_harness_tool_roles::test_components::FILE_TOOLS,
            Path::new(root),
            Arc::clone(files) as Arc<dyn trogonai_harness_host::DirectoryTree>,
            Arc::clone(files) as Arc<dyn trogonai_harness_host::fs::FileSystem>,
        ),
        "the file tools are components; run mise run harness:components"
    );
    registry
}
