//! Ready-to-use [`crate::surface::parse::Config`] fixtures.
//!
//! The credential resolver borrows session storage, secret storage, OAuth transport, environment,
//! and clock. Keep [`TestConfigDeps`] alive while its resolver and configuration are borrowed.
//!
//! ```ignore
//! let deps = TestConfigDeps::new();
//! let resolver = deps.credential_resolver();
//! let cfg = deps.config(&resolver);
//! ```

#![expect(
    dead_code,
    reason = "counting_mcp_runtime_for_test and FailingProfileConfigForTest \
              stay unused here until surface::run ports the MCP-diagnostic \
              dispatch test that consumes them; TestConfigDeps::private_dir and \
              TestConfigDeps::timer are kept alive for `sessions`'s clones to \
              borrow and are never read directly"
)]

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use trogonai_harness_agent::context_contract::{
    InitialContextInput, ProviderContext, Registry as ContextRegistry, StaticContextInput, TransientContextInput,
};
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_auth::{CredentialResolver, NoOAuthTransport, SessionStore};
use trogonai_harness_config::PromptPolicy;
use trogonai_harness_config::configured_provider::Registry as ConfiguredProviderRegistry;
use trogonai_harness_config::steps::MaxAgentSteps;
use trogonai_harness_gateway::{ChatUrl, GatewayProvider};
use trogonai_harness_host::memory::{FixedClock, FixedTimer, OfflineTransport};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{Clock, NoEnvironment, NoSecretStore, NoUrlOpener, PrivateDirHandle, PrivateStore};
use trogonai_harness_mcp::command_provider::{AddIntent, ProfileAddResult, ProfileRemoveResult};
use trogonai_harness_mcp::contract::{ProfileConfigDiagnostic, ProfileConfigInspector};
use trogonai_harness_tooling::devbox::{DevboxControl, DevboxError, DevboxOutcome};
use trogonai_harness_tooling::modes::{Modes, ReadOnlyTools};
use trogonai_harness_tooling::{
    DevboxProvider, OutputLimit, Progress, ProviderRequest, ProviderResponse, SearchProvider, SearchProviderError,
    WebSearchPolicy,
};
use trogonai_harness_types::{Channel, Credential, Message, ModeId, ModelId};

use crate::surface::parse;

/// A [`DevboxProvider`] that reports no sandbox is there, unconditionally.
#[derive(Debug, Default)]
pub(crate) struct UnavailableDevboxForTest;

#[async_trait]
impl DevboxProvider for UnavailableDevboxForTest {
    async fn execute(
        &self,
        _command: &str,
        _cwd: &str,
        _control: &DevboxControl,
    ) -> Result<DevboxOutcome, DevboxError> {
        Ok(DevboxOutcome::NotThere)
    }
}

/// A [`SearchProvider`] for a host with no web search backend.
#[derive(Debug, Clone, Default)]
struct UnavailableSearchProviderForTest {
    policy: WebSearchPolicy,
}

#[async_trait]
impl SearchProvider for UnavailableSearchProviderForTest {
    fn policy(&self) -> &WebSearchPolicy {
        &self.policy
    }

    async fn execute(
        &self,
        _request: ProviderRequest,
        _progress: &mut (dyn for<'p> FnMut(Progress<'p>) + Send),
    ) -> Result<ProviderResponse, SearchProviderError> {
        Err(SearchProviderError::ProviderUnavailable)
    }
}

/// Answers "no MCP runtime is available", unconditionally.
pub(crate) fn no_mcp_runtime_for_test() -> parse::LoadMcpRuntimeFn {
    Arc::new(|_capabilities| Ok(None))
}

/// Profile mutation is unavailable in this fixture.
pub(crate) fn unavailable_add_mcp_profile_server_for_test() -> parse::AddMcpProfileServerFn {
    Rc::new(|_| Err("HomeNotSet".to_owned()))
}

/// Profile mutation is unavailable in this fixture.
pub(crate) fn unavailable_remove_mcp_profile_server_for_test() -> parse::RemoveMcpProfileServerFn {
    Rc::new(|_| Err("HomeNotSet".to_owned()))
}

/// Project trust mutation is unavailable in this fixture.
pub(crate) fn unavailable_attempt_project_mcp_mutation_for_test() -> parse::AttemptProjectMcpMutationFn {
    Rc::new(|_, _| Err("ProjectMcpMutationUnavailable".to_owned()))
}

/// Language-server trust is unavailable in this fixture.
pub(crate) fn unavailable_language_server_trust_for_test() -> parse::LanguageServerTrustFn {
    Rc::new(|_, _| Err("LanguageServerTrustUnavailable".to_owned()))
}

/// Records one `trogonai-agent mcp add` profile mutation for dispatch tests.
#[must_use]
pub(crate) fn capture_mcp_profile_add_for_test() -> (parse::AddMcpProfileServerFn, Rc<Cell<usize>>) {
    let calls = Rc::new(Cell::new(0));
    let counted = Rc::clone(&calls);
    let add: parse::AddMcpProfileServerFn = Rc::new(move |intent| {
        counted.set(counted.get() + 1);
        match intent {
            AddIntent::Local { name, command, args } => {
                assert_eq!(name, "fixture");
                assert_eq!(command, "node");
                assert_eq!(args, ["server.js"]);
            }
            AddIntent::Http { .. } | AddIntent::Slack { .. } => {
                panic!("expected a local add intent")
            }
        }
        Ok(ProfileAddResult {
            profile_path: "/tmp/test-home/.trogonai-agent/mcp.json".to_owned(),
            warning: None,
        })
    });
    (add, calls)
}

/// Records one `trogonai-agent mcp remove` profile mutation for dispatch tests.
#[must_use]
pub(crate) fn capture_mcp_profile_remove_for_test() -> (parse::RemoveMcpProfileServerFn, Rc<Cell<usize>>) {
    let calls = Rc::new(Cell::new(0));
    let counted = Rc::clone(&calls);
    let remove: parse::RemoveMcpProfileServerFn = Rc::new(move |name| {
        counted.set(counted.get() + 1);
        assert_eq!(name, "fixture");
        Ok(ProfileRemoveResult {
            profile_path: "/tmp/test-home/.trogonai-agent/mcp.json".to_owned(),
            removed: true,
            warning: None,
        })
    });
    (remove, calls)
}

/// Records one `trogonai-agent mcp trust` project mutation for dispatch tests.
#[must_use]
pub(crate) fn capture_attempt_project_mcp_mutation_for_test() -> (parse::AttemptProjectMcpMutationFn, Rc<Cell<usize>>) {
    let calls = Rc::new(Cell::new(0));
    let counted = Rc::clone(&calls);
    let attempt: parse::AttemptProjectMcpMutationFn = Rc::new(move |_workspace_root, action| {
        counted.set(counted.get() + 1);
        assert_eq!(
            action,
            trogonai_harness_config::ProjectMcpAction::Approve("fixture".to_owned())
        );
        Ok(())
    });
    (attempt, calls)
}

/// Loads a runtime with one configured server when the workspace matches.
#[must_use]
pub(crate) fn configured_mcp_runtime_for_test() -> parse::LoadMcpRuntimeFn {
    Arc::new(|_capabilities| {
        let mut runtime = trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime::new(
            trogonai_harness_mcp::elicitation::Capabilities::default(),
        );
        runtime
            .add_server(trogonai_harness_mcp::server_runtime::catalog::McpServerConfig {
                name: "fixture".to_owned(),
                command: Some("node".to_owned()),
                ..Default::default()
            })
            .expect("fixture server");
        Ok(Some(runtime))
    })
}

/// Answers "no MCP runtime is available", unconditionally, and counts how
/// many times it was asked.
#[must_use]
pub(crate) fn counting_mcp_runtime_for_test() -> (parse::LoadMcpRuntimeFn, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let load: parse::LoadMcpRuntimeFn = Arc::new(move |_capabilities| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(None)
    });
    (load, calls)
}

/// Looks at the user-level MCP profile configuration and always reports
/// nothing wrong with it, without looking at anything.
#[derive(Debug, Default)]
struct ClearProfileConfigForTest;

#[async_trait]
impl ProfileConfigInspector for ClearProfileConfigForTest {
    async fn inspect(&self, _home: Option<&str>) -> ProfileConfigDiagnostic {
        ProfileConfigDiagnostic::Clear
    }
}

/// Looks at the user-level MCP profile configuration and always reports it
/// as invalid JSON, without looking at anything, counting how many times it
/// was asked.
///
/// Uses `Arc<AtomicUsize>` rather than `Rc<Cell<usize>>` because `ProfileConfigInspector` (declared in `trogonai-harness-mcp`, outside this file's ownership) is `#[async_trait]` without `?Send`, so implementors' futures must be `Send`.
#[derive(Debug, Default)]
pub(crate) struct FailingProfileConfigForTest {
    calls: Arc<AtomicUsize>,
}

impl FailingProfileConfigForTest {
    /// A fresh double and a handle to the counter it will update.
    #[must_use]
    pub fn new() -> (Self, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        (
            Self {
                calls: Arc::clone(&calls),
            },
            calls,
        )
    }
}

#[async_trait]
impl ProfileConfigInspector for FailingProfileConfigForTest {
    async fn inspect(&self, _home: Option<&str>) -> ProfileConfigDiagnostic {
        self.calls.fetch_add(1, Ordering::Relaxed);
        ProfileConfigDiagnostic::Failed(trogonai_harness_mcp::contract::ProfileConfigError::new(
            "McpConfigInvalidJson",
        ))
    }
}

#[derive(Debug, Default)]
struct SurfaceNoopContextProvider;

#[async_trait]
impl trogonai_harness_agent::context_contract::ContextProvider for SurfaceNoopContextProvider {
    fn id(&self) -> &str {
        "test.surface_context"
    }

    async fn gather_project_context(&self, _input: &InitialContextInput<'_>) -> ProviderContext {
        ProviderContext::default()
    }

    fn append_static(&self, _input: &StaticContextInput<'_>, _messages: &mut Vec<Message>) {}

    async fn append_transient(&self, _input: &TransientContextInput<'_>, _messages: &mut Vec<Message>) {}
}

/// A mode id a static string is known to satisfy.
fn mode_id(raw: &str) -> ModeId {
    ModeId::new(raw).expect("a static mode id")
}

/// Everything a [`parse::Config`] fixture needs somewhere to live, so the
/// [`trogonai_harness_auth::credentials::CredentialResolver`] it hands out has something
/// stable to borrow. See the module doc for why this is two steps rather
/// than one.
pub(crate) struct TestConfigDeps {
    /// Kept alive for [`Self::sessions`] to hold a clone of; the field itself
    /// is never read again once [`Self::new`] has taken its clones.
    private_dir: Arc<MemoryPrivateDir>,
    clock: Arc<FixedClock>,
    /// Kept alive for [`Self::sessions`] to hold a clone of; the field itself
    /// is never read again once [`Self::new`] has taken its clones.
    timer: Arc<FixedTimer>,
    sessions: SessionStore,
    secrets: NoSecretStore,
    oauth_transport: NoOAuthTransport,
    env: NoEnvironment,
    configured_providers: ConfiguredProviderRegistry,
}

impl TestConfigDeps {
    /// Builds every owned dependency [`Self::config`] needs to borrow from.
    #[must_use]
    pub fn new() -> Self {
        let private_dir = MemoryPrivateDir::new();
        let clock = Arc::new(FixedClock::new());
        let timer = Arc::new(FixedTimer::on((*clock).clone()));
        let sessions = SessionStore::new(
            PrivateStore::new(Arc::clone(&private_dir) as Arc<dyn PrivateDirHandle>),
            Arc::clone(&clock) as Arc<dyn Clock>,
            Arc::clone(&timer) as Arc<dyn trogonai_harness_host::Timer>,
        );
        Self {
            private_dir,
            clock,
            timer,
            sessions,
            secrets: NoSecretStore,
            oauth_transport: NoOAuthTransport,
            env: NoEnvironment,
            configured_providers: ConfiguredProviderRegistry::default(),
        }
    }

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

    /// The fixture itself: every field `testConfig` sets, translated onto
    /// [`parse::Config`]'s shape.
    #[must_use]
    pub fn config<'a>(
        &'a self,
        credential_resolver: &'a CredentialResolver<'a>,
    ) -> parse::Config<'a, OfflineTransport> {
        parse::Config {
            launch: test_launch_config(),
            version: "0.0.0".to_owned(),
            revision: String::new(),
            build_channel: Channel::default(),
            session_titles: true,
            command_catalog: trogonai_harness_commands::TOP_LEVEL_REGISTRY,
            config_command: None,
            mcp_tracer: trogonai_harness_host::Tracer::disabled(),
            url_opener: Box::new(NoUrlOpener),
            skill_root_policy: trogonai_harness_skills::contract::RootPolicy {
                managed_root_source: Some(trogonai_harness_skills::contract::SkillSource::GlobalTrogonai),
                ..trogonai_harness_skills::contract::RootPolicy::default()
            },
            inspect_mcp_profile_config: Box::new(ClearProfileConfigForTest),
            load_mcp_runtime: no_mcp_runtime_for_test(),
            add_mcp_profile_server: unavailable_add_mcp_profile_server_for_test(),
            remove_mcp_profile_server: unavailable_remove_mcp_profile_server_for_test(),
            attempt_project_mcp_mutation: unavailable_attempt_project_mcp_mutation_for_test(),
            language_server_trust: unavailable_language_server_trust_for_test(),
            credential_resolver,
            search_provider: Arc::new(UnavailableSearchProviderForTest::default()),
            gateway_credential: None,
            environment: Arc::new(NoEnvironment),
            command_shell: Arc::new(crate::ask::fixed_command_shell_for_test()),
            mcp_seams: Rc::new(crate::ask::mcp_seams::AskMcpSeams::new(
                Arc::clone(&self.private_dir) as Arc<dyn PrivateDirHandle>,
                Arc::new(OfflineTransport),
                Arc::new(NoSecretStore),
                Arc::clone(&self.clock) as Arc<dyn Clock>,
                Arc::clone(&self.timer) as Arc<dyn trogonai_harness_host::Timer>,
                Arc::new(trogonai_harness_host::memory::FixedEntropy::zeroed()),
                "0.0.0",
            )),
        }
    }
}

/// The `launch` half of [`TestConfigDeps::config`]'s fixture.
///
/// Split out because [`LaunchConfig`] carries no lifetime of its own: every
/// field here is owned outright, so nothing about it needs [`TestConfigDeps`]
/// to hold it alive.
fn test_launch_config() -> LaunchConfig<OfflineTransport> {
    LaunchConfig::new(
        ModelId::new("rust-model").expect("a valid model id"),
        MaxAgentSteps::from_count(42),
        1,
        ChatUrl::default(),
        "/v1/models",
        GatewayProvider::new(
            OfflineTransport,
            Credential::new("rust-fixture-key").expect("a non-empty credential"),
        ),
        Box::new(NoSecretStore),
        PromptPolicy::new("system"),
        ContextRegistry::new(Arc::new(SurfaceNoopContextProvider)),
        Modes::new(mode_id("surface"), ReadOnlyTools::default(), Vec::new()),
        10,
        1024,
        100,
        200,
        OutputLimit { max_bytes: 4096 },
        OutputLimit { max_bytes: 4096 },
        8,
    )
    .with_devbox_provider(Box::new(UnavailableDevboxForTest))
}

/// Loader double that answers with a credential-free startup state.
pub(crate) fn stub_load_startup_state_without_credentials(
    _model: &str,
    _steps: MaxAgentSteps,
) -> Result<trogonai_harness_agent::startup_state::StartupState, trogonai_harness_agent::startup_state::StartupStateError>
{
    Ok(trogonai_harness_agent::startup_state::StartupState {
        saved_models: trogonai_harness_config::ModelPreferences::new(),
        service_tier: trogonai_harness_types::service_tier::ServiceTierSelection::default(),
        workspace_root: trogonai_harness_workspace::root::WorkspaceRoot::new("/tmp/trogonai")
            .expect("a workspace root"),
        workspace_access: trogonai_harness_workspace::access::WorkspaceAccess::empty(false),
        credential: None,
        credential_onboarding_skipped: false,
        session_titles: true,
        stored_key_status: trogonai_harness_auth::credentials::StoredKeyReadStatus::default(),
        active_provider: trogonai_harness_types::ProviderId::Gateway,
        configured_providers: trogonai_harness_config::Registry::default(),
        selected_model: String::new(),
        configured_model: String::new(),
        model_source: trogonai_harness_config::layers::ConfigSource::default(),
        permission_mode: trogonai_harness_contracts::PermissionMode::default(),
        review_backend: trogonai_harness_config::ReviewBackend::GatewayChat(
            trogonai_harness_types::ModelId::new(trogonai_harness_config::DEFAULT_REVIEW_MODEL).unwrap(),
        ),
        yolo_acknowledged: false,
        permission_rules: trogonai_harness_permissions::rule::PermissionRuleSet::default(),
        permission_rules_unreadable: false,
        agent_step_limit: _steps,
        subagent_step_limit: Default::default(),
        turn_tokens: Default::default(),
        running_subagent_limit: Default::default(),
        session_tokens: Default::default(),
        subagent_worktrees: true,
        project_notes: false,
        session_history: false,
        notes_review: false,
        prompt_cache_keepalive: false,
        max_tool_result_bytes: trogonai_harness_tooling::limits::OutputLimit::DEFAULT,
        context_limits: trogonai_harness_config::context_limits::Limits::default(),
        context_enabled: true,
        fast_mode: false,
        provider_routing: trogonai_harness_types::ProviderRouting::gateway_default(),
        slash_menu_categories: true,
        collapse_tool_calls: false,
        auto_upgrade: true,
        update_channel: Channel::default(),
        startup_scrollback: true,
        prompt_history_enabled: true,
        prompt_history_store_allowed: true,
        config_diagnostics: Vec::new(),
        effort: trogonai_harness_types::config::ReasoningEffort::default(),
        first_call_tool_choice: trogonai_harness_contracts::provider::ToolChoice::default(),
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
    })
}

/// Loader double that must not run.
pub(crate) fn failing_startup_state_without_credentials(
    _model: &str,
    _steps: MaxAgentSteps,
) -> Result<trogonai_harness_agent::startup_state::StartupState, trogonai_harness_agent::startup_state::StartupStateError>
{
    Err(trogonai_harness_agent::startup_state::StartupStateError::Paths(
        trogonai_harness_config::PathsError::InvalidWorkspaceRoot,
    ))
}
