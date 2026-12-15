//! Everything a run has decided before its first turn.

use std::path::PathBuf;
use std::sync::Arc;

use trogonai_harness_auth::credentials::{CredentialError, CredentialResolver, LoadMode, StoredKeyReadStatus};
use trogonai_harness_auth::{AuthMode, AuthStatus, SelectedCredential};
use trogonai_harness_config::ConfigDiagnostic;
use trogonai_harness_config::context_limits::Limits;
use trogonai_harness_config::layers::ConfigSource;
use trogonai_harness_config::loader::{LoadError, SettingsLoader};
use trogonai_harness_config::paths::{ConfigPaths, PathsError};
use trogonai_harness_config::settings::Settings;
use trogonai_harness_config::settings_store::Store;
use trogonai_harness_config::sound::SoundLevel;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_contracts::provider::ToolChoice;
use trogonai_harness_host::{Environment, FileSystem};
use trogonai_harness_permissions::rule::PermissionRuleSet;
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_types::channel::Channel;
use trogonai_harness_types::config::{CredentialSource, ReasoningEffort};
use trogonai_harness_types::provider::{ProviderBindError, ProviderId, ProviderSelection};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_workspace::access::{AccessError, DirectoryIdentities, WorkspaceAccess};
use trogonai_harness_workspace::commands::CommittedDirectories;
use trogonai_harness_workspace::root::WorkspaceRoot;

/// Everything a run decided before its first turn.
#[derive(Debug, Clone)]
pub struct StartupState {
    /// The workspace this run is for.
    pub workspace_root: WorkspaceRoot,
    /// Which directories beyond the root this run reaches, and how.
    pub workspace_access: WorkspaceAccess,
    /// The credential the run answers with, if one resolved.
    pub credential: Option<SelectedCredential>,
    /// Whether the run has already been told there is no credential.
    ///
    /// Set only by the interactive bootstrap this crate does not carry; it
    /// stays `false` for every path here.
    pub credential_onboarding_skipped: bool,
    /// Whether completed turns may generate a session title.
    pub session_titles: bool,
    /// Why the stored key was not the credential, when it was not.
    pub stored_key_status: StoredKeyReadStatus,
    /// The provider route new turns run on.
    pub active_provider: ProviderId,
    /// Profile-validated definitions retained for dispatch and permission review.
    pub configured_providers: trogonai_harness_config::Registry,
    /// The model new turns run on.
    pub selected_model: String,
    /// What the settings said the model was, before an override.
    pub configured_model: String,
    /// The model saved for each provider, so a session moved to another
    /// provider can take the model chosen for it there.
    pub saved_models: trogonai_harness_config::ModelPreferences,
    /// Which file decided the model.
    pub model_source: ConfigSource,
    /// When the run asks before acting.
    pub permission_mode: PermissionMode,
    /// Typed automatic-review transport selected by profile configuration.
    pub review_backend: trogonai_harness_config::ReviewBackend,
    /// Whether the person has been told what the unguarded mode means.
    pub yolo_acknowledged: bool,
    /// The rules this run's settings stated.
    pub permission_rules: PermissionRuleSet,
    /// Whether [`Self::permission_rules`] is the refusal standing in for rules
    /// that could not be read, which no rule added for this run may widen.
    pub permission_rules_unreadable: bool,
    /// How many steps this run may take.
    pub agent_step_limit: trogonai_harness_config::steps::MaxAgentSteps,
    /// How many steps one turn of a child session may take, before the cap
    /// its parent runs under is applied as well.
    pub subagent_step_limit: trogonai_harness_config::steps::MaxAgentSteps,
    /// How many tokens the model replies of one turn may use.
    pub turn_tokens: trogonai_harness_config::MaxTurnTokens,
    /// How many children of one root session may run a turn at once.
    pub running_subagent_limit: trogonai_harness_config::MaxRunningSubagents,
    /// How many tokens one session may spend across all its turns.
    pub session_tokens: trogonai_harness_config::MaxSessionTokens,
    /// Whether a child may ask for a git worktree of its own.
    pub subagent_worktrees: bool,
    /// Whether the agent keeps notes for its later sessions in the project.
    pub project_notes: bool,
    /// Whether the agent searches the transcripts of the project's earlier sessions.
    pub session_history: bool,
    /// Whether the project notes are checked against the sessions since they
    /// were last checked before a new session's first turn.
    pub notes_review: bool,
    /// Whether an idle session keeps its prompt cache warm.
    pub prompt_cache_keepalive: bool,
    /// How much of a tool result reaches the model.
    pub max_tool_result_bytes: OutputLimit,
    /// How much of anything this run will read into a turn.
    pub context_limits: Limits,
    /// Whether the project's own instructions are loaded.
    pub context_enabled: bool,
    /// Whether to ask the model for faster inference.
    pub fast_mode: bool,
    /// Durable premium choice and this launch's temporary override.
    pub service_tier: trogonai_harness_types::service_tier::ServiceTierSelection,
    /// Which gateway providers may serve this run's turns.
    pub provider_routing: trogonai_harness_types::ProviderRouting,
    /// Whether slash-command results are grouped.
    pub slash_menu_categories: bool,
    /// Whether a group of tool calls is shown as one summary.
    pub collapse_tool_calls: bool,
    /// Whether the runtime installs a newer build on its own.
    pub auto_upgrade: bool,
    /// Which builds the runtime upgrades to.
    pub update_channel: Channel,
    /// Whether terminal output is restored at startup.
    pub startup_scrollback: bool,
    /// Whether accepted prompts are kept for history.
    pub prompt_history_enabled: bool,
    /// Whether a prompt may be written back to the person's own settings.
    pub prompt_history_store_allowed: bool,
    /// What the settings merge could not read.
    pub config_diagnostics: Vec<ConfigDiagnostic>,
    /// The language servers that run here, when any: the person's own and the
    /// workspace's they approved, with the rest of the workspace's pending.
    pub language_servers: Option<trogonai_harness_config::LanguageServers>,
    /// How long diagnostics are waited for.
    pub language_server_timings: trogonai_harness_config::LanguageServerTimings,
    /// How hard the model thinks.
    pub effort: ReasoningEffort,
    /// What the model is told to do with tools on the first call of a turn.
    pub first_call_tool_choice: ToolChoice,
    /// Whether the status line shows context usage.
    pub statusline_context: bool,
    /// Whether the status line shows the session title.
    pub statusline_session: bool,
    /// Whether the status line shows the workspace and its branch.
    pub statusline_workspace: bool,
    /// Whether the status line shows the provider plan's fullest window.
    pub statusline_plan: bool,
    /// Whether a finished turn is announced.
    pub notification_turn_end: bool,
    /// Whether a turn waiting on the person is announced.
    pub notification_attention_required: bool,
    /// Whether a session at its limits is announced.
    pub notification_max: bool,
    /// Configured theme name from settings, before `TROGONAI_AGENT_THEME` overrides it.
    pub theme: Option<String>,
    /// Whether the interactive theme is watched for changes.
    ///
    /// Set only by the interactive bootstrap this crate does not carry; it
    /// stays `false` for every path here.
    pub theme_monitor_enabled: bool,
    /// Where linked skills may resolve beyond their own roots, profile entries first.
    pub skill_symlink_authorities: trogonai_harness_skills::SymlinkAuthorities,
}

impl StartupState {
    /// The bearer token to answer with, unless it needs refreshing first.
    #[must_use]
    pub fn api_key(&self, now: UnixMillis) -> Option<&str> {
        let credential = self.credential.as_ref()?;
        if credential.needs_refresh_at(now) {
            return None;
        }
        Some(credential.token.expose())
    }

    /// What this run may ask the model catalog for.
    #[must_use]
    pub fn model_catalog_access(&self, now: UnixMillis) -> trogonai_harness_auth::credentials::CatalogAccess<'_> {
        trogonai_harness_auth::credentials::catalog_access_at(self.credential.as_ref(), now)
    }

    /// The team the credential is scoped to, unless it needs refreshing first.
    #[must_use]
    pub fn gateway_team(&self, now: UnixMillis) -> Option<&str> {
        let credential = self.credential.as_ref()?;
        if credential.needs_refresh_at(now) {
            return None;
        }
        credential.gateway_team()
    }

    /// Resolves this run's directory scope again, for a relaunch.
    ///
    /// # Errors
    ///
    /// [`AccessError`] when a command-line directory cannot be resolved.
    pub async fn apply_workspace_launch(
        &mut self,
        identities: &DirectoryIdentities,
        command_line_directories: &[PathBuf],
        saved_suppressed: bool,
    ) -> Result<(), AccessError> {
        let relaunched = self
            .workspace_access
            .relaunched(
                identities,
                &self.workspace_root,
                command_line_directories,
                saved_suppressed,
            )
            .await?;
        self.workspace_access = relaunched;
        Ok(())
    }
}

/// The few settings a status line reports before a run has finished starting.
#[derive(Debug, Clone)]
pub struct StartupStatus {
    /// The workspace this run is for.
    pub workspace_root: WorkspaceRoot,
    /// The provider route new turns run on.
    pub provider: ProviderId,
    /// The model new turns run on.
    pub selected_model: String,
    /// Where `selected_model` came from.
    pub model_origin: trogonai_harness_output::ModelOrigin,
    /// The reasoning effort a new session starts with.
    pub effort: ReasoningEffort,
    /// How the runtime is signed in, as much of it as is safe to show.
    pub auth: AuthStatus,
    /// When the run asks before acting.
    pub permission_mode: PermissionMode,
    /// How many steps this run may take.
    pub agent_step_limit: trogonai_harness_config::steps::MaxAgentSteps,
    /// Which builds the runtime upgrades to.
    pub update_channel: Channel,
    /// What the settings merge could not read.
    pub config_diagnostics: Vec<ConfigDiagnostic>,
}

/// Whether fast mode is on and whether it is bound to the active model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartupFastMode {
    /// Whether the run asks for faster inference.
    pub enabled: bool,
    /// Whether fast mode is tied to the model that decided it.
    pub model_bound: bool,
}

/// What one run asks for on top of the saved provider and model.
///
/// Neither half is written back: a run route lasts for the run that named it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunRoute {
    provider: Option<ProviderId>,
    model: Option<trogonai_harness_types::ModelId>,
}

impl RunRoute {
    /// The saved provider and model, with nothing asked for on top.
    #[must_use]
    pub fn saved() -> Self {
        Self::default()
    }

    /// Runs on `provider` instead of the saved one.
    #[must_use]
    pub fn on_provider(mut self, provider: ProviderId) -> Self {
        self.provider = Some(provider);
        self
    }

    /// Runs on `model`, which stands in for a provider without a saved model.
    #[must_use]
    pub fn with_model(mut self, model: trogonai_harness_types::ModelId) -> Self {
        self.model = Some(model);
        self
    }

    /// The provider this run asked for, if any.
    #[must_use]
    pub fn provider(&self) -> Option<ProviderId> {
        self.provider
    }

    /// The model this run asked for, if any.
    #[must_use]
    pub fn model(&self) -> Option<&trogonai_harness_types::ModelId> {
        self.model.as_ref()
    }
}

/// Why a provider-scoped model could not be chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProviderSelectionError {
    /// Codex is the active route but no Codex model is configured.
    #[error(
        "no Codex model is selected; run `trogonai-agent provider codex` to choose one, or set a model for this run with --model or TROGONAI_AGENT_MODEL"
    )]
    CodexModelNotSelected,
    /// Grok is the active route but no Grok model is configured.
    #[error(
        "no Grok model is selected; run `trogonai-agent provider grok` to choose one, or set a model for this run with --model or TROGONAI_AGENT_MODEL"
    )]
    GrokModelNotSelected,
    /// A configured provider is active but no model is selected for it.
    #[error(
        "no model is selected for {label}; run `trogonai-agent provider {label} <model>` to choose one, or set a model for this run with --model or TROGONAI_AGENT_MODEL",
        label = .0.label()
    )]
    ConfiguredModelNotSelected(ProviderId),
}

/// Why a run's starting state could not be worked out.
#[derive(Debug, thiserror::Error)]
pub enum StartupStateError {
    /// The workspace root could not be turned into paths to read.
    #[error(transparent)]
    Paths(#[from] PathsError),
    /// A settings file could not be read.
    #[error(transparent)]
    Settings(#[from] LoadError),
    /// A configured or command-line directory could not be resolved.
    #[error(transparent)]
    Access(#[from] AccessError),
    /// A credential could not be resolved.
    #[error(transparent)]
    Credential(#[from] CredentialError),
    /// The active provider route has no model configured.
    #[error(transparent)]
    ProviderSelection(#[from] ProviderSelectionError),
    /// The provider this run asked for is not a usable configured connection.
    #[error(transparent)]
    ProviderBind(#[from] ProviderBindError),
}

/// Loads a run's starting state for the workspace at `paths`, resolving a
/// credential through `resolver`.
///
/// # Errors
///
/// [`StartupStateError`] when the settings, the workspace's directory scope,
/// or the credential could not be worked out.
pub async fn load_startup_state(
    paths: &ConfigPaths,
    profile: Option<&Store>,
    files: Arc<dyn FileSystem>,
    environment: &dyn Environment,
    default_model: &str,
    default_agent_step_limit: trogonai_harness_config::steps::MaxAgentSteps,
    resolver: &CredentialResolver<'_>,
) -> Result<StartupState, StartupStateError> {
    load_startup_state_with_auth_mode(
        paths,
        profile,
        files,
        environment,
        default_model,
        default_agent_step_limit,
        AuthMode::Local,
        Some(resolver),
    )
    .await
}

/// Loads a run's starting state, honoring how auth is managed.
///
/// Host-managed runs never resolve a local credential; local runs refresh when
/// needed when a resolver is supplied.
///
/// # Errors
///
/// [`StartupStateError`] when settings, workspace scope, or credentials fail.
#[allow(clippy::too_many_arguments)]
pub async fn load_startup_state_with_auth_mode(
    paths: &ConfigPaths,
    profile: Option<&Store>,
    files: Arc<dyn FileSystem>,
    environment: &dyn Environment,
    default_model: &str,
    default_agent_step_limit: trogonai_harness_config::steps::MaxAgentSteps,
    auth_mode: AuthMode,
    resolver: Option<&CredentialResolver<'_>>,
) -> Result<StartupState, StartupStateError> {
    load_startup_state_for_run(
        paths,
        profile,
        files,
        environment,
        default_model,
        default_agent_step_limit,
        auth_mode,
        resolver,
        &RunRoute::saved(),
    )
    .await
}

/// Loads a run's starting state for a run that may name its own provider or
/// model, refreshing a local credential when needed.
///
/// `run`'s model stands in for a provider without a saved model; callers still apply it over
/// the selected or resumed model.
///
/// # Errors
///
/// [`StartupStateError`] when settings, workspace scope, credentials, or the
/// run's provider and model selection fail.
#[allow(clippy::too_many_arguments)]
pub async fn load_startup_state_for_run(
    paths: &ConfigPaths,
    profile: Option<&Store>,
    files: Arc<dyn FileSystem>,
    environment: &dyn Environment,
    default_model: &str,
    default_agent_step_limit: trogonai_harness_config::steps::MaxAgentSteps,
    auth_mode: AuthMode,
    resolver: Option<&CredentialResolver<'_>>,
    run: &RunRoute,
) -> Result<StartupState, StartupStateError> {
    let credentials = match (auth_mode, resolver) {
        (AuthMode::Local, Some(resolver)) => Some((resolver, LoadMode::RefreshIfNeeded)),
        _ => None,
    };
    load_startup_state_from_owned_workspace(
        paths,
        profile,
        files,
        environment,
        default_model,
        default_agent_step_limit,
        credentials,
        run,
    )
    .await
}

/// Loads a run's starting state without resolving a credential.
///
/// # Errors
///
/// [`StartupStateError`] when the settings or the workspace's directory scope
/// could not be worked out.
pub async fn load_startup_state_without_credentials(
    paths: &ConfigPaths,
    profile: Option<&Store>,
    files: Arc<dyn FileSystem>,
    environment: &dyn Environment,
    default_model: &str,
    default_agent_step_limit: trogonai_harness_config::steps::MaxAgentSteps,
) -> Result<StartupState, StartupStateError> {
    load_startup_state_from_owned_workspace(
        paths,
        profile,
        files,
        environment,
        default_model,
        default_agent_step_limit,
        None,
        &RunRoute::saved(),
    )
    .await
}

/// Which stored-credential source a run prefers, read on its own.
///
/// A full load settles this as part of resolving a credential; a deferred
/// resolution that runs after the first frame needs it before it can call
/// [`trogonai_harness_auth::credentials::CredentialResolver::resolve_for_provider`], and
/// re-reading local settings a second time is not the slow step a deferral
/// exists to avoid.
///
/// # Errors
///
/// [`StartupStateError`] when the settings could not be read.
pub async fn startup_credential_source_preference(
    paths: &ConfigPaths,
    profile: Option<&Store>,
    files: Arc<dyn FileSystem>,
    environment: &dyn Environment,
) -> Result<Option<CredentialSource>, StartupStateError> {
    let mut loader = SettingsLoader::new(paths, Arc::clone(&files));
    if let Some(profile) = profile {
        loader = loader.reading_profile(profile);
    }
    let detailed = loader.detailed(environment).await?;
    Ok(detailed.settings.credential_source)
}

/// Loads a run's starting state for a workspace embedded under a stated home,
/// with no credential resolution.
///
/// # Errors
///
/// [`StartupStateError`] when the workspace root is empty or the settings or
/// directory scope could not be worked out.
pub async fn load_embedded_startup_state(
    files: Arc<dyn FileSystem>,
    home: &std::path::Path,
    workspace_root: &std::path::Path,
    environment: &dyn Environment,
    default_model: &str,
    default_agent_step_limit: trogonai_harness_config::steps::MaxAgentSteps,
    run: &RunRoute,
) -> Result<StartupState, StartupStateError> {
    let canonical_root = files
        .canonicalize(workspace_root)
        .await
        .unwrap_or_else(|_| workspace_root.to_path_buf());
    let paths = ConfigPaths::in_home(home, canonical_root)?;
    load_startup_state_from_owned_workspace(
        &paths,
        None,
        files,
        environment,
        default_model,
        default_agent_step_limit,
        None,
        run,
    )
    .await
}

/// Loads a run's starting state, reading only a stored credential and never
/// refreshing one over the network.
///
/// # Errors
///
/// [`StartupStateError`] when the settings or the workspace's directory scope
/// could not be worked out.
pub async fn load_catalog_startup_state(
    paths: &ConfigPaths,
    files: Arc<dyn FileSystem>,
    environment: &dyn Environment,
    default_model: &str,
    default_agent_step_limit: trogonai_harness_config::steps::MaxAgentSteps,
    resolver: &CredentialResolver<'_>,
) -> Result<StartupState, StartupStateError> {
    load_catalog_startup_state_with_auth_mode(
        paths,
        files,
        environment,
        default_model,
        default_agent_step_limit,
        AuthMode::Local,
        resolver,
    )
    .await
}

/// Loads startup state from stored credentials only, honoring auth mode.
///
/// # Errors
///
/// [`StartupStateError`] when settings or workspace scope fail.
pub async fn load_catalog_startup_state_with_auth_mode(
    paths: &ConfigPaths,
    files: Arc<dyn FileSystem>,
    environment: &dyn Environment,
    default_model: &str,
    default_agent_step_limit: trogonai_harness_config::steps::MaxAgentSteps,
    auth_mode: AuthMode,
    resolver: &CredentialResolver<'_>,
) -> Result<StartupState, StartupStateError> {
    let credentials = match auth_mode {
        AuthMode::Local => Some((resolver, LoadMode::Stored)),
        AuthMode::HostManaged => None,
    };
    load_startup_state_from_owned_workspace(
        paths,
        None,
        files,
        environment,
        default_model,
        default_agent_step_limit,
        credentials,
        &RunRoute::saved(),
    )
    .await
}

/// A minimal starting state for an embedded libtrogonai session.
///
/// No settings merge, no credential resolution, and no workspace access beyond the stated root.
/// # Errors
///
/// [`StartupStateError::Paths`] when the workspace root is empty.
pub fn load_libtrogonai_startup_state(
    workspace_root: impl Into<String>,
    model: impl Into<String>,
    default_agent_step_limit: trogonai_harness_config::steps::MaxAgentSteps,
) -> Result<StartupState, StartupStateError> {
    let model = model.into();
    Ok(StartupState {
        saved_models: trogonai_harness_config::ModelPreferences::new(),
        service_tier: trogonai_harness_types::service_tier::ServiceTierSelection::default(),
        workspace_root: WorkspaceRoot::new(workspace_root.into()).map_err(|_| PathsError::InvalidWorkspaceRoot)?,
        workspace_access: WorkspaceAccess::empty(false),
        credential: None,
        credential_onboarding_skipped: false,
        session_titles: true,
        stored_key_status: StoredKeyReadStatus::default(),
        active_provider: ProviderId::Gateway,
        configured_providers: trogonai_harness_config::Registry::default(),
        selected_model: model.clone(),
        configured_model: model,
        model_source: ConfigSource::CompiledDefault,
        permission_mode: PermissionMode::Auto,
        review_backend: trogonai_harness_config::ReviewBackend::GatewayChat(
            const { trogonai_harness_types::ModelId::from_static(trogonai_harness_config::DEFAULT_REVIEW_MODEL) },
        ),
        yolo_acknowledged: false,
        permission_rules: PermissionRuleSet::default(),
        permission_rules_unreadable: false,
        agent_step_limit: default_agent_step_limit,
        subagent_step_limit: trogonai_harness_config::DEFAULT_SUBAGENT_STEPS,
        turn_tokens: trogonai_harness_config::MaxTurnTokens::Unbounded,
        running_subagent_limit: trogonai_harness_config::DEFAULT_RUNNING_SUBAGENTS,
        session_tokens: trogonai_harness_config::MaxSessionTokens::Unbounded,
        subagent_worktrees: true,
        project_notes: false,
        session_history: false,
        notes_review: true,
        prompt_cache_keepalive: false,
        max_tool_result_bytes: OutputLimit::DEFAULT,
        context_limits: Limits::default(),
        context_enabled: false,
        fast_mode: false,
        provider_routing: trogonai_harness_types::ProviderRouting::gateway_default(),
        slash_menu_categories: true,
        collapse_tool_calls: false,
        auto_upgrade: false,
        update_channel: Channel::default(),
        startup_scrollback: true,
        prompt_history_enabled: false,
        prompt_history_store_allowed: false,
        config_diagnostics: Vec::new(),
        effort: ReasoningEffort::default(),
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
    })
}

/// Loads the few settings a status line reports, without building a run's
/// full starting state.
///
/// # Errors
///
/// [`StartupStateError`] when the settings could not be read.
pub async fn load_startup_status(
    paths: &ConfigPaths,
    profile: Option<&Store>,
    files: Arc<dyn FileSystem>,
    environment: &dyn Environment,
    default_model: &str,
    default_agent_step_limit: trogonai_harness_config::steps::MaxAgentSteps,
    resolver: &CredentialResolver<'_>,
) -> Result<StartupStatus, StartupStateError> {
    load_startup_status_with_auth_mode(
        paths,
        profile,
        files,
        environment,
        default_model,
        default_agent_step_limit,
        AuthMode::Local,
        resolver,
    )
    .await
}

/// Loads status-line settings, honoring how auth is managed.
///
/// # Errors
///
/// [`StartupStateError`] when settings cannot be read or provider selection fails.
#[allow(clippy::too_many_arguments)]
pub async fn load_startup_status_with_auth_mode(
    paths: &ConfigPaths,
    profile: Option<&Store>,
    files: Arc<dyn FileSystem>,
    environment: &dyn Environment,
    default_model: &str,
    default_agent_step_limit: trogonai_harness_config::steps::MaxAgentSteps,
    auth_mode: AuthMode,
    resolver: &CredentialResolver<'_>,
) -> Result<StartupStatus, StartupStateError> {
    let mut loader = SettingsLoader::new(paths, Arc::clone(&files));
    if let Some(profile) = profile {
        loader = loader.reading_profile(profile);
    }
    let detailed = loader.detailed(environment).await?;
    let settings = &detailed.settings;

    let run_model = model_env_override(environment);
    let configured = configured_provider_selection(default_model, settings, None, run_model.as_ref())?;
    let selected_model = initial_model_id(environment, configured.model.as_str(), None);
    let model_origin = match (&run_model, settings.models.get(configured.provider)) {
        (Some(_), _) => trogonai_harness_output::ModelOrigin::Environment,
        (None, Some(_)) => trogonai_harness_output::ModelOrigin::Settings,
        (None, None) => trogonai_harness_output::ModelOrigin::Default,
    };
    let auth = if auth_mode == AuthMode::HostManaged {
        AuthStatus::from_source(CredentialSource::HostManaged).with_connection_flags(true, true, true)
    } else {
        resolver
            .status_snapshot_for_provider(
                Some(configured.provider),
                settings.credential_source,
                &trogonai_harness_host::cancel::CancelToken::new(),
            )
            .await
    };

    Ok(StartupStatus {
        workspace_root: paths_workspace_root(paths)?,
        provider: configured.provider,
        selected_model,
        model_origin,
        effort: settings.effort.clone().unwrap_or_default(),
        auth,
        permission_mode: load_permission_mode(environment, settings.permission_mode),
        agent_step_limit: load_agent_step_limit(environment, default_agent_step_limit, settings.max_agent_steps),
        update_channel: settings.update_channel.unwrap_or_default(),
        config_diagnostics: detailed.diagnostics,
    })
}

/// Which model the active provider route runs on.
///
/// Each provider keeps its own model preference; the gateway route alone falls back to the
/// compiled default, and a provider with nothing saved accepts the model chosen for this run.
/// `provider_override` stands in for the saved provider for one run.
///
/// # Errors
///
/// [`ProviderSelectionError`] when a provider without a default has neither a
/// saved model nor a run model.
pub fn configured_provider_selection(
    default_model: &str,
    settings: &Settings,
    provider_override: Option<ProviderId>,
    run_model: Option<&trogonai_harness_types::ModelId>,
) -> Result<ProviderSelection, ProviderSelectionError> {
    let provider = provider_override.unwrap_or_else(|| settings.active_provider());
    let model = match (settings.models.get(provider), provider, run_model) {
        (Some(model), _, _) => model.model_id().clone(),
        (None, ProviderId::Gateway, _) => match trogonai_harness_types::ModelId::new(default_model) {
            Ok(model) => model,
            Err(_) => return Err(ProviderSelectionError::ConfiguredModelNotSelected(provider)),
        },
        (None, _, Some(run_model)) => run_model.clone(),
        (None, ProviderId::Codex, None) => {
            return Err(ProviderSelectionError::CodexModelNotSelected);
        }
        (None, ProviderId::Grok, None) => return Err(ProviderSelectionError::GrokModelNotSelected),
        (None, ProviderId::Configured(_), None) => {
            // A built-in provider names the model to use until one is saved.
            // An absent `providers` key still answers for built-ins.
            let empty = trogonai_harness_config::Registry::default();
            let fallback = settings
                .providers
                .as_ref()
                .unwrap_or(&empty)
                .default_model(provider.label())
                .and_then(|model| trogonai_harness_types::ModelId::new(model).ok());
            match fallback {
                Some(model) => model,
                None => return Err(ProviderSelectionError::ConfiguredModelNotSelected(provider)),
            }
        }
    };
    Ok(ProviderSelection { provider, model })
}

/// The trimmed `TROGONAI_AGENT_MODEL`, absent when unset, blank, or not a model id.
#[must_use]
pub fn model_env_override(environment: &dyn Environment) -> Option<trogonai_harness_types::ModelId> {
    let raw = environment.var("TROGONAI_AGENT_MODEL")?;
    trogonai_harness_types::ModelId::new(raw.trim()).ok()
}

/// Decides whether fast mode is enabled for a run and whether it binds to the model.
#[must_use]
pub fn resolve_startup_fast_mode(
    provider: ProviderId,
    model_source: ConfigSource,
    configured_fast_mode: Option<bool>,
    fast_mode_source: ConfigSource,
    model_bound: Option<bool>,
    binding_source: ConfigSource,
) -> StartupFastMode {
    if let Some(enabled) = configured_fast_mode {
        return StartupFastMode {
            enabled,
            model_bound: enabled
                && model_bound == Some(true)
                && model_source == fast_mode_source
                && fast_mode_source == binding_source,
        };
    }
    let enabled = provider == ProviderId::Gateway && model_source == ConfigSource::CompiledDefault;
    StartupFastMode {
        enabled,
        model_bound: enabled,
    }
}

fn paths_workspace_root(paths: &ConfigPaths) -> Result<WorkspaceRoot, StartupStateError> {
    WorkspaceRoot::new(paths.workspace_root()).map_err(|_| PathsError::InvalidWorkspaceRoot.into())
}

#[allow(clippy::too_many_arguments)]
async fn load_startup_state_from_owned_workspace(
    paths: &ConfigPaths,
    profile: Option<&Store>,
    files: Arc<dyn FileSystem>,
    environment: &dyn Environment,
    default_model: &str,
    default_agent_step_limit: trogonai_harness_config::steps::MaxAgentSteps,
    credentials: Option<(&CredentialResolver<'_>, LoadMode)>,
    run: &RunRoute,
) -> Result<StartupState, StartupStateError> {
    let workspace_root = paths_workspace_root(paths)?;

    let mut loader = SettingsLoader::new(paths, Arc::clone(&files));
    if let Some(profile) = profile {
        loader = loader.reading_profile(profile);
    }
    let detailed = loader.detailed(environment).await?;
    let settings = &detailed.settings;

    let identities = DirectoryIdentities::new(Arc::clone(&files));
    let saved = match detailed.committed_directories() {
        CommittedDirectories::Unusable => Vec::new(),
        CommittedDirectories::Saved(saved) => saved.sources,
    };
    let workspace_access = WorkspaceAccess::load(&identities, &workspace_root, &saved, &[], false).await?;

    let provider_override = run
        .provider()
        .map(|provider| provider.bind(&settings.providers.clone().unwrap_or_default()))
        .transpose()?;
    let run_model = run.model().cloned().or_else(|| model_env_override(environment));
    let configured = configured_provider_selection(default_model, settings, provider_override, run_model.as_ref())?;
    let configured_model = configured.model.as_str().to_string();
    let mut model_source = match provider_override {
        Some(provider) => detailed.sources.model_of(provider),
        None => detailed.model_source(),
    };
    let selected_model = initial_model_id(environment, &configured_model, None);
    if has_process_model_override(environment) {
        model_source = ConfigSource::ProcessOverride;
    }

    let (credential, stored_key_status) = match credentials {
        Some((resolver, mode)) => {
            let resolution = resolver
                .resolve_for_provider(
                    mode,
                    configured.provider,
                    settings.credential_source,
                    &trogonai_harness_host::cancel::CancelToken::new(),
                )
                .await;
            (resolution.credential, resolution.stored_key_status)
        }
        None => (None, StoredKeyReadStatus::default()),
    };

    let skill_symlink_authorities = trogonai_harness_skills::SymlinkAuthorities::resolve(
        files.as_ref(),
        settings.skill_symlink_authorities.as_ref(),
        environment,
    )
    .await;

    let preferences = resolve_preferences(settings, environment, default_agent_step_limit);

    Ok(StartupState {
        workspace_root,
        workspace_access,
        credential,
        credential_onboarding_skipped: false,
        session_titles: preferences.session_titles,
        stored_key_status,
        active_provider: configured.provider,
        configured_providers: settings.providers.clone().unwrap_or_default(),
        selected_model,
        configured_model,
        saved_models: settings.models.clone(),
        model_source,
        permission_mode: load_permission_mode(environment, settings.permission_mode),
        review_backend: settings.review_backend_with_environment(environment),
        yolo_acknowledged: settings.yolo_acknowledged.unwrap_or(false),
        permission_rules: settings.permission_rules.clone().unwrap_or_default(),
        permission_rules_unreadable: detailed.permission_rules_unreadable,
        agent_step_limit: preferences.agent_step_limit,
        subagent_step_limit: preferences.subagent_step_limit,
        turn_tokens: preferences.turn_tokens,
        running_subagent_limit: preferences.running_subagent_limit,
        session_tokens: preferences.session_tokens,
        subagent_worktrees: preferences.subagent_worktrees,
        project_notes: preferences.project_notes,
        session_history: preferences.session_history,
        notes_review: preferences.notes_review,
        prompt_cache_keepalive: preferences.prompt_cache_keepalive,
        max_tool_result_bytes: preferences.max_tool_result_bytes,
        context_limits: settings.resolve_context_limits(&[]),
        context_enabled: preferences.context_enabled,
        service_tier: trogonai_harness_types::service_tier::ServiceTierSelection {
            persisted: settings.service_tier.unwrap_or_default(),
            process_override: detailed.service_tier_override,
        },
        fast_mode: settings.fast_mode.unwrap_or(false),
        provider_routing: settings.provider_routing(),
        slash_menu_categories: preferences.slash_menu_categories,
        collapse_tool_calls: preferences.collapse_tool_calls,
        auto_upgrade: preferences.auto_upgrade,
        update_channel: preferences.update_channel,
        startup_scrollback: preferences.startup_scrollback,
        prompt_history_enabled: preferences.prompt_history_enabled,
        prompt_history_store_allowed: detailed.may_store_prompt_history,
        config_diagnostics: detailed.diagnostics,
        effort: settings.effort.clone().unwrap_or_default(),
        first_call_tool_choice: settings.first_call_tool_choice.clone().unwrap_or_default(),
        statusline_context: preferences.statusline_context,
        statusline_session: preferences.statusline_session,
        statusline_workspace: preferences.statusline_workspace,
        statusline_plan: preferences.statusline_plan,
        notification_turn_end: preferences.notification_turn_end,
        notification_attention_required: preferences.notification_attention_required,
        notification_max: preferences.notification_max,
        theme: preferences.theme,
        theme_monitor_enabled: false,
        skill_symlink_authorities,
        // The person's own servers and the workspace's they approved.
        language_servers: settings.admitted_language_servers(),
        language_server_timings: settings.language_server_timings.unwrap_or_default(),
    })
}

/// Resolved preferences shared by startup and the read-only configuration surface.
#[derive(Debug, Clone)]
pub struct ResolvedPreferences {
    /// Step budget after the existing process override.
    pub agent_step_limit: trogonai_harness_config::MaxAgentSteps,
    /// Step budget of one child session turn,
    /// [`trogonai_harness_config::DEFAULT_SUBAGENT_STEPS`] when nobody set one.
    pub subagent_step_limit: trogonai_harness_config::MaxAgentSteps,
    /// Token budget of one turn after the process override, no cap when nobody set one.
    pub turn_tokens: trogonai_harness_config::MaxTurnTokens,
    /// How many children of one root may run a turn at once,
    /// [`trogonai_harness_config::DEFAULT_RUNNING_SUBAGENTS`] when nobody set one.
    pub running_subagent_limit: trogonai_harness_config::MaxRunningSubagents,
    /// How many tokens one session may spend, after the process override;
    /// no ceiling when nobody set one.
    pub session_tokens: trogonai_harness_config::MaxSessionTokens,
    /// Whether a child may ask for a worktree of its own, offered when nobody said.
    pub subagent_worktrees: bool,
    /// Whether the agent keeps project notes, off when nobody said.
    pub project_notes: bool,
    /// Whether the agent searches earlier sessions, off when nobody said.
    pub session_history: bool,
    /// Whether the notes are checked against earlier sessions, on when nobody said.
    pub notes_review: bool,
    /// Whether an idle session keeps its prompt cache warm, off when nobody said.
    pub prompt_cache_keepalive: bool,
    /// Tool-result budget admitted by its owner.
    pub max_tool_result_bytes: OutputLimit,
    /// Whether project instructions participate.
    pub context_enabled: bool,
    /// Whether slash commands are grouped.
    pub slash_menu_categories: bool,
    /// Whether tool calls are summarized together.
    pub collapse_tool_calls: bool,
    /// Whether session titles are generated.
    pub session_titles: bool,
    /// Whether automatic upgrades are enabled for this process.
    pub auto_upgrade: bool,
    /// Selected release stream.
    pub update_channel: Channel,
    /// Whether startup restores scrollback.
    pub startup_scrollback: bool,
    /// Whether accepted prompts are remembered.
    pub prompt_history_enabled: bool,
    /// Whether context usage appears on the status line.
    pub statusline_context: bool,
    /// Whether the session appears on the status line.
    pub statusline_session: bool,
    /// Whether the workspace appears on the status line.
    pub statusline_workspace: bool,
    /// Whether the provider plan's fullest window appears on the status line.
    pub statusline_plan: bool,
    /// Whether turn completion is announced.
    pub notification_turn_end: bool,
    /// Whether requested attention is announced.
    pub notification_attention_required: bool,
    /// Whether every notification is enabled.
    pub notification_max: bool,
    /// Configured theme before the renderer's explicit environment selection.
    pub theme: Option<String>,
}

/// Resolves the admitted preference subset without credentials or filesystem access.
#[must_use]
pub fn resolve_preferences(
    settings: &Settings,
    environment: &dyn Environment,
    default_steps: trogonai_harness_config::MaxAgentSteps,
) -> ResolvedPreferences {
    let sound = sound_env_override(environment);
    let on = sound.map(|level| level != SoundLevel::Off);
    let max = sound.map(|level| level == SoundLevel::Max);
    ResolvedPreferences {
        agent_step_limit: load_agent_step_limit(environment, default_steps, settings.max_agent_steps),
        subagent_step_limit: settings
            .max_subagent_steps
            .unwrap_or(trogonai_harness_config::DEFAULT_SUBAGENT_STEPS),
        turn_tokens: load_turn_tokens(environment, settings.max_turn_tokens),
        running_subagent_limit: settings.max_running_subagents.unwrap_or_default(),
        session_tokens: load_session_tokens(environment, settings.max_session_tokens),
        subagent_worktrees: settings.subagent_worktrees.unwrap_or(true),
        project_notes: settings.project_notes.unwrap_or(false),
        session_history: settings.session_history.unwrap_or(false),
        notes_review: settings.notes_review.unwrap_or(true),
        prompt_cache_keepalive: settings.prompt_cache_keepalive.unwrap_or(false),
        max_tool_result_bytes: OutputLimit::resolved(settings.max_tool_result_bytes),
        context_enabled: settings.context.unwrap_or(true),
        slash_menu_categories: settings.slash_menu_categories.unwrap_or(true),
        collapse_tool_calls: settings.collapse_tool_calls.unwrap_or(false),
        session_titles: settings.session_titles.unwrap_or(true),
        auto_upgrade: environment.var("TROGONAI_AGENT_AUTO_UPGRADE").as_deref() != Some("0")
            && settings.auto_upgrade.unwrap_or(true),
        update_channel: settings.update_channel.unwrap_or_default(),
        startup_scrollback: settings.startup_scrollback.unwrap_or(true),
        prompt_history_enabled: settings.prompt_history_enabled.unwrap_or(true),
        statusline_context: settings.statusline_context.unwrap_or(false),
        statusline_session: settings.statusline_session.unwrap_or(false),
        statusline_workspace: settings.statusline_workspace.unwrap_or(false),
        statusline_plan: settings.statusline_plan.unwrap_or(false),
        notification_turn_end: on
            .or(settings.notification_turn_end)
            .unwrap_or_else(default_notifications_enabled),
        notification_attention_required: on
            .or(settings.notification_attention_required)
            .unwrap_or_else(default_notifications_enabled),
        notification_max: max.or(settings.notification_max).unwrap_or(false),
        theme: settings.theme.clone(),
    }
}

impl ResolvedPreferences {
    /// Returns only a preference from the generic allowlist, never dedicated authority.
    #[must_use]
    pub fn value(
        &self,
        descriptor: &trogonai_harness_config::settings_registry::SettingDescriptor,
    ) -> Option<serde_json::Value> {
        Some(match descriptor.key {
            "context" => serde_json::to_value(self.context_enabled).ok()?,
            "max_agent_steps" => serde_json::to_value(self.agent_step_limit.count()).ok()?,
            "max_subagent_steps" => serde_json::to_value(self.subagent_step_limit.count()).ok()?,
            "max_turn_tokens" => serde_json::to_value(self.turn_tokens.count()).ok()?,
            "max_running_subagents" => serde_json::to_value(self.running_subagent_limit.count()).ok()?,
            "max_session_tokens" => serde_json::to_value(self.session_tokens.count()).ok()?,
            "subagent_worktrees" => serde_json::to_value(self.subagent_worktrees).ok()?,
            "project_notes" => serde_json::to_value(self.project_notes).ok()?,
            "session_history" => serde_json::to_value(self.session_history).ok()?,
            "notes_review" => serde_json::to_value(self.notes_review).ok()?,
            "prompt_cache_keepalive" => serde_json::to_value(self.prompt_cache_keepalive).ok()?,
            "max_tool_result_bytes" => serde_json::to_value(self.max_tool_result_bytes.max_bytes).ok()?,
            "slash_menu_categories" => serde_json::to_value(self.slash_menu_categories).ok()?,
            "collapse_tool_calls" => serde_json::to_value(self.collapse_tool_calls).ok()?,
            "session_titles" => serde_json::to_value(self.session_titles).ok()?,
            "auto_upgrade" => serde_json::to_value(self.auto_upgrade).ok()?,
            "update_channel" => serde_json::to_value(self.update_channel.label()).ok()?,
            "startup_scrollback" => serde_json::to_value(self.startup_scrollback).ok()?,
            "prompt_history.enabled" => serde_json::to_value(self.prompt_history_enabled).ok()?,
            "status_line.context" => serde_json::to_value(self.statusline_context).ok()?,
            "status_line.session" => serde_json::to_value(self.statusline_session).ok()?,
            "status_line.workspace" => serde_json::to_value(self.statusline_workspace).ok()?,
            "status_line.plan" => serde_json::to_value(self.statusline_plan).ok()?,
            "sound.turn_end" => serde_json::to_value(self.notification_turn_end).ok()?,
            "sound.attention_required" => serde_json::to_value(self.notification_attention_required).ok()?,
            "sound.max" => serde_json::to_value(self.notification_max).ok()?,
            "theme" => serde_json::to_value(&self.theme).ok()?,
            _ => return None,
        })
    }
}

fn default_notifications_enabled() -> bool {
    trogonai_harness_host::Target::current().operating_system() == trogonai_harness_host::OperatingSystem::MacOs
}

fn load_permission_mode(environment: &dyn Environment, configured: Option<PermissionMode>) -> PermissionMode {
    let fallback = configured.unwrap_or_default();
    let Some(raw) = environment.var("TROGONAI_AGENT_PERMISSION_MODE") else {
        return fallback;
    };
    PermissionMode::parse(&raw).unwrap_or(fallback)
}

fn load_agent_step_limit(
    environment: &dyn Environment,
    fallback: trogonai_harness_config::steps::MaxAgentSteps,
    configured: Option<trogonai_harness_config::steps::MaxAgentSteps>,
) -> trogonai_harness_config::steps::MaxAgentSteps {
    let raw = environment.var("TROGONAI_AGENT_MAX_AGENT_STEPS");
    trogonai_harness_config::steps::MaxAgentSteps::resolve(configured, fallback, raw.as_deref())
}

fn load_turn_tokens(
    environment: &dyn Environment,
    configured: Option<trogonai_harness_config::MaxTurnTokens>,
) -> trogonai_harness_config::MaxTurnTokens {
    let raw = environment.var("TROGONAI_AGENT_MAX_TURN_TOKENS");
    trogonai_harness_config::MaxTurnTokens::resolve(
        configured,
        trogonai_harness_config::MaxTurnTokens::Unbounded,
        raw.as_deref(),
    )
}

fn load_session_tokens(
    environment: &dyn Environment,
    configured: Option<trogonai_harness_config::MaxSessionTokens>,
) -> trogonai_harness_config::MaxSessionTokens {
    let raw = environment.var("TROGONAI_AGENT_MAX_SESSION_TOKENS");
    trogonai_harness_config::MaxSessionTokens::resolve(
        configured,
        trogonai_harness_config::MaxSessionTokens::Unbounded,
        raw.as_deref(),
    )
}

fn initial_model_id(environment: &dyn Environment, default_model: &str, configured: Option<&str>) -> String {
    if let Some(raw) = environment.var("TROGONAI_AGENT_MODEL") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    configured.unwrap_or(default_model).to_string()
}

fn has_process_model_override(environment: &dyn Environment) -> bool {
    environment
        .var("TROGONAI_AGENT_MODEL")
        .is_some_and(|raw| !raw.trim().is_empty())
}

fn sound_env_override(environment: &dyn Environment) -> Option<SoundLevel> {
    let raw = environment.var("TROGONAI_AGENT_SOUND")?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("max") {
        return Some(SoundLevel::Max);
    }
    let off = trimmed == "0" || trimmed.eq_ignore_ascii_case("false") || trimmed.eq_ignore_ascii_case("off");
    Some(if off { SoundLevel::Off } else { SoundLevel::On })
}

/// Applies admitted non-authority settings for this run without saving them.
pub fn apply_run_settings(
    state: &mut StartupState,
    settings: &trogonai_harness_config::Settings,
    environment: &dyn trogonai_harness_host::Environment,
) {
    if let Some(value) = settings.session_titles {
        state.session_titles = value;
    }
    if let Some(value) = settings.context {
        state.context_enabled = value;
    }
    if let Some(value) = settings.max_agent_steps {
        state.agent_step_limit = environment
            .var("TROGONAI_AGENT_MAX_AGENT_STEPS")
            .as_deref()
            .and_then(trogonai_harness_config::MaxAgentSteps::parse)
            .unwrap_or(value);
    }
    if let Some(value) = settings.max_subagent_steps {
        state.subagent_step_limit = value;
    }
    if let Some(value) = settings.max_turn_tokens {
        state.turn_tokens = load_turn_tokens(environment, Some(value));
    }
    if let Some(value) = settings.max_running_subagents {
        state.running_subagent_limit = value;
    }
    if let Some(value) = settings.max_session_tokens {
        state.session_tokens = load_session_tokens(environment, Some(value));
    }
    if let Some(value) = settings.subagent_worktrees {
        state.subagent_worktrees = value;
    }
    if let Some(value) = settings.project_notes {
        state.project_notes = value;
    }
    if let Some(value) = settings.session_history {
        state.session_history = value;
    }
    if let Some(value) = settings.notes_review {
        state.notes_review = value;
    }
    if let Some(value) = settings.prompt_cache_keepalive {
        state.prompt_cache_keepalive = value;
    }
    if let Some(value) = settings.max_tool_result_bytes {
        state.max_tool_result_bytes.max_bytes = value;
    }
    if let Some(value) = settings.slash_menu_categories {
        state.slash_menu_categories = value;
    }
    if let Some(value) = settings.collapse_tool_calls {
        state.collapse_tool_calls = value;
    }
    if let Some(value) = settings.auto_upgrade {
        state.auto_upgrade = environment.var("TROGONAI_AGENT_AUTO_UPGRADE").as_deref() != Some("0") && value;
    }
    if let Some(value) = settings.update_channel {
        state.update_channel = value;
    }
    if let Some(value) = settings.startup_scrollback {
        state.startup_scrollback = value;
    }
    if let Some(value) = settings.prompt_history_enabled {
        state.prompt_history_enabled = value;
    }
    if let Some(value) = settings.statusline_context {
        state.statusline_context = value;
    }
    if let Some(value) = settings.statusline_session {
        state.statusline_session = value;
    }
    if let Some(value) = settings.statusline_workspace {
        state.statusline_workspace = value;
    }
    if let Some(value) = settings.statusline_plan {
        state.statusline_plan = value;
    }
    if sound_env_override(environment).is_none() {
        if let Some(value) = settings.notification_turn_end {
            state.notification_turn_end = value;
        }
        if let Some(value) = settings.notification_attention_required {
            state.notification_attention_required = value;
        }
        if let Some(value) = settings.notification_max {
            state.notification_max = value;
        }
    }
    if let Some(value) = settings.theme.as_ref() {
        state.theme = Some(value.clone());
    }
}

#[cfg(test)]
mod tests;
