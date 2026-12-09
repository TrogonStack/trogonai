//! What one settings file said, and what several of them say together.
//!
//! Every field is optional because a settings file states what a person cared
//! to state and nothing else. That is what makes layering possible: a project
//! file that says nothing about the model is not a project file that says the
//! model is empty.

use trogonai_harness_contracts::{PermissionMode, ToolChoice};
use trogonai_harness_host::Environment;
use trogonai_harness_permissions::PermissionRuleSet;
use trogonai_harness_types::Channel;
use trogonai_harness_types::config::{CredentialSource, ReasoningEffort};
use trogonai_harness_types::provider::ProviderBindError;
use trogonai_harness_types::{ModelId, ProviderId, ProviderOrder, ProviderRouting};

use crate::configured_provider::Registry;
use crate::context_limits::{LimitOverride, Limits, Overrides};
use crate::layers::{ConfigSource, ConfigSources, SourcedSetting};
use crate::model_preferences::{ModelPreferences, TooManyModelPreferencesError};
use crate::settings_model::SettingsModel;
use crate::skill_authorities::SkillSymlinkAuthorities;
use crate::steps::MaxAgentSteps;

mod constants;
pub use constants::DEFAULT_REVIEW_MODEL;
use constants::ENV_PADDING;

/// The transport selected for automatic permission review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewBackend {
    /// Review through the gateway language-model endpoint.
    GatewayChat(ModelId),
    /// Review through the gateway evaluation-model endpoint using Jev.
    GatewayEvaluationJev,
    /// Review directly under the explicitly selected TypeSafe account.
    DirectTypeSafeJev(TypeSafeReviewAccount),
}

/// Owned authority for direct Jev permission review.
///
/// The account is selected by `TYPESAFE_API_KEY`; gateway credentials and
/// account-specific environment slots never supply direct review authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeSafeReviewAccount {
    credential: trogonai_harness_types::Credential,
    endpoint: TypeSafeReviewEndpoint,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TypeSafeReviewEndpoint(String);

impl TypeSafeReviewAccount {
    /// Reads explicitly selected authority and the upstream endpoint override.
    #[must_use]
    pub fn from_environment(environment: &dyn Environment) -> Option<Self> {
        let raw = trogonai_harness_types::SecretBytes::new(environment.var("TYPESAFE_API_KEY")?.into_bytes());
        if raw.expose_text().trim_matches(ENV_PADDING).is_empty() {
            return None;
        }
        Some(Self {
            credential: trogonai_harness_types::Credential::new(raw.expose_text()).ok()?,
            endpoint: TypeSafeReviewEndpoint(
                environment
                    .var("TYPESAFE_BASE_URL")
                    .unwrap_or_else(|| "https://api.typesafe.ai/v1/systemone".to_owned()),
            ),
        })
    }

    /// The authority lent only to the direct TypeSafe request.
    #[must_use]
    pub fn credential(&self) -> &trogonai_harness_types::Credential {
        &self.credential
    }

    /// The endpoint selected for this account's evaluation.
    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.endpoint.0
    }
}

/// Why configured provider selection could not be resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProviderResolveError {
    /// `TROGONAI_AGENT_PROVIDER` does not name a known provider.
    #[error("TROGONAI_AGENT_PROVIDER does not name a provider")]
    InvalidProvider,
    /// The provider name could not be bound to a route.
    #[error(transparent)]
    Bind(#[from] ProviderBindError),
}

/// What one settings file, or one stack of them, states.
///
/// Here the option says that, so the flag and the value cannot disagree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    /// Configured providers declared in settings files.
    pub providers: Option<Registry>,
    /// Per-provider model preferences merged from all layers.
    pub models: ModelPreferences,
    /// Which route new turns run on.
    pub provider: Option<ProviderId>,
    /// When the session asks before acting.
    pub permission_mode: Option<PermissionMode>,
    /// Which credential to answer with.
    pub credential_source: Option<CredentialSource>,
    /// Whether the person has been told what the unguarded mode means.
    pub yolo_acknowledged: Option<bool>,
    /// How many steps one run may take.
    pub max_agent_steps: Option<MaxAgentSteps>,
    /// How many steps one turn of a child session may take, on top of
    /// whatever caps the run that delegated to it. Unset means
    /// [`crate::steps::DEFAULT_SUBAGENT_STEPS`]; `0` means no cap.
    pub max_subagent_steps: Option<MaxAgentSteps>,
    /// How many tokens the model replies of one turn may use; `0` means no cap.
    pub max_turn_tokens: Option<crate::MaxTurnTokens>,
    /// How many children of one root session may run a turn at once. Unset
    /// means [`crate::DEFAULT_RUNNING_SUBAGENTS`]; `0` means no cap.
    pub max_running_subagents: Option<crate::MaxRunningSubagents>,
    /// How many tokens one session may spend across all its turns before
    /// its turns stop sending requests. Unset or `0` means no ceiling.
    pub max_session_tokens: Option<crate::MaxSessionTokens>,
    /// Whether a child may ask for a git worktree of its own. Unset means
    /// offered; `false` takes the choice out of the subagent tool entirely.
    pub subagent_worktrees: Option<bool>,
    /// Whether the agent keeps notes for its later sessions in the project,
    /// shown at the start of each turn. Unset means off.
    pub project_notes: Option<bool>,
    /// Whether the agent searches the transcripts of the project's earlier
    /// sessions, and is told to at the start of each turn. Unset means off.
    pub session_history: Option<bool>,
    /// Whether, before the first turn of a new session, a model call checks the
    /// project notes against what the user said in the sessions since they were
    /// last checked, and rewrites them. Only meaningful with `project_notes`.
    /// Unset means on: the first turn waits for the check, and a wrong line left
    /// in the notes is otherwise acted on before anything corrects it.
    pub notes_review: Option<bool>,
    /// Whether an idle session re-sends its last request shortly before an
    /// Anthropic provider's five-minute prompt cache expires, so the next turn
    /// reads the conversation from the cache. Unset means off.
    pub prompt_cache_keepalive: Option<bool>,
    /// How much of a tool result reaches the model.
    pub max_tool_result_bytes: Option<usize>,
    /// What this file said about the limits on text a session did not write.
    pub context_limits: Overrides,
    /// What the model is told to do with tools on the first call of a turn.
    pub first_call_tool_choice: Option<ToolChoice>,
    /// Whether the project's own instructions are loaded.
    pub context: Option<bool>,
    /// Whether to ask the model for faster inference.
    pub fast_mode: Option<bool>,
    /// Explicit premium latency preference from a settings layer.
    pub service_tier: Option<trogonai_harness_types::service_tier::ServiceTierPreference>,
    /// Gateway providers to try, first preference first. An empty order a
    /// stronger file states clears one a weaker file set.
    pub provider_order: Option<ProviderOrder>,
    /// Whether the provider order restricts rather than prefers.
    pub provider_strict: Option<bool>,
    /// Whether slash-command results are grouped.
    pub slash_menu_categories: Option<bool>,
    /// Whether a group of tool calls is shown as one summary.
    pub collapse_tool_calls: Option<bool>,
    /// Whether the runtime installs a newer build on its own.
    pub auto_upgrade: Option<bool>,
    /// Which builds the runtime upgrades to.
    pub update_channel: Option<Channel>,
    /// Which named theme the runtime draws with.
    pub theme: Option<String>,
    /// Whether terminal output is restored at startup.
    pub startup_scrollback: Option<bool>,
    /// Whether accepted prompts are kept for history.
    pub prompt_history_enabled: Option<bool>,
    /// How hard the model thinks.
    pub effort: Option<ReasoningEffort>,
    /// Which model performs automatic permission review.
    pub review_model: Option<SettingsModel>,
    /// Whether the status line shows context usage.
    pub statusline_context: Option<bool>,
    /// Whether the status line shows the session title.
    pub statusline_session: Option<bool>,
    /// Whether the status line shows the workspace and its branch.
    pub statusline_workspace: Option<bool>,
    /// Whether the status line shows how much of the provider plan's
    /// fullest limit window is used.
    pub statusline_plan: Option<bool>,
    /// Whether the runtime names a session from its first prompt.
    pub session_titles: Option<bool>,
    /// Whether a finished turn is announced.
    pub notification_turn_end: Option<bool>,
    /// Whether a turn waiting on the person is announced.
    pub notification_attention_required: Option<bool>,
    /// Whether a session at its limits is announced.
    pub notification_max: Option<bool>,
    /// The rules this file stated, which replace rather than extend.
    pub permission_rules: Option<PermissionRuleSet>,
    /// Where symlinked skills may resolve to, which replaces rather than extends.
    pub skill_symlink_authorities: Option<SkillSymlinkAuthorities>,
    /// The language servers this file configures, which replace rather than extend.
    pub language_servers: Option<crate::language_servers::LanguageServers>,
    /// How long diagnostics are waited for.
    pub language_server_timings: Option<crate::language_servers::LanguageServerTimings>,
    /// The language servers the project's own file configures, which run only
    /// once the person approves them. Only a project file states these.
    pub workspace_language_servers: Option<crate::language_servers::LanguageServers>,
    /// Which workspace servers the person approved or declined for this
    /// workspace. Only the person's own workspace block states these.
    pub language_server_approvals: Option<crate::language_servers::LanguageServerApprovals>,
    /// The checks `run_check` may run, which replace rather than extend.
    /// Only the person's own settings state these.
    pub checks: Option<crate::checks::Checks>,
}

impl Settings {
    /// Nothing stated.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The language servers that run here: the person's own, then the
    /// workspace's that they approved for its current command, with the rest
    /// of the workspace's listed as pending.
    #[must_use]
    pub fn admitted_language_servers(&self) -> Option<crate::language_servers::LanguageServers> {
        let none = crate::language_servers::LanguageServerApprovals::default();
        crate::language_servers::admit(
            self.language_servers.as_ref(),
            self.workspace_language_servers.as_ref(),
            self.language_server_approvals.as_ref().unwrap_or(&none),
        )
    }

    /// Whether this file stated the setting whose source is remembered.
    ///
    /// Only the settings a merged configuration reports a source for are here.
    /// The rest are merged the same way but nobody asks where they came from.
    /// Which route is in force when nobody stated one.
    #[must_use]
    pub fn active_provider(&self) -> ProviderId {
        self.provider.unwrap_or(ProviderId::Gateway)
    }

    /// The model the active route runs on, if any.
    #[must_use]
    pub fn active_model(&self) -> Option<&SettingsModel> {
        self.models.get(self.active_provider())
    }

    /// Whether this file explicitly states `setting`.
    #[must_use]
    pub fn states(&self, setting: SourcedSetting) -> bool {
        match setting {
            SourcedSetting::Model => self.active_model().is_some(),
            SourcedSetting::PermissionMode => self.permission_mode.is_some(),
            SourcedSetting::Effort => self.effort.is_some(),
            SourcedSetting::FastMode => self.fast_mode.is_some(),
            SourcedSetting::ServiceTier => self.service_tier.is_some(),
            SourcedSetting::SlashMenuCategories => self.slash_menu_categories.is_some(),
            SourcedSetting::CollapseToolCalls => self.collapse_tool_calls.is_some(),
            SourcedSetting::StartupScrollback => self.startup_scrollback.is_some(),
            SourcedSetting::PromptHistory => self.prompt_history_enabled.is_some(),
            SourcedSetting::StatuslineContext => self.statusline_context.is_some(),
            SourcedSetting::StatuslineSession => self.statusline_session.is_some(),
            SourcedSetting::SessionTitles => self.session_titles.is_some(),
            SourcedSetting::NotificationTurnEnd => self.notification_turn_end.is_some(),
            SourcedSetting::NotificationAttentionRequired => self.notification_attention_required.is_some(),
            SourcedSetting::NotificationMax => self.notification_max.is_some(),
        }
    }

    /// Record this file as the decider of everything it stated.
    ///
    /// Asking each setting whether it was stated moves that from something to remember to
    /// something the compiler will not let go unanswered.
    pub fn state_sources(&self, sources: &mut ConfigSources, source: ConfigSource) {
        for (provider, _model) in self.models.iter() {
            sources.state_model(provider, source);
        }
        if self.provider.is_some() {
            sources.state_provider(source);
        }
        for setting in SourcedSetting::ALL {
            if self.states(setting) {
                sources.state(setting, source);
            }
        }
    }

    /// Layer a stronger file over this one.
    ///
    /// Only what `incoming` states is taken, so a file is never weakened by a
    /// stronger file that had nothing to say. Rules are the exception the runtime has
    /// always made: a file that states any rule states all of them, because a
    /// person removing a rule from their own file expects it gone and not
    /// still in force from underneath.
    pub fn merge(&mut self, incoming: Settings) -> Result<(), TooManyModelPreferencesError> {
        let Settings {
            providers,
            models,
            provider,
            permission_mode,
            credential_source,
            yolo_acknowledged,
            max_agent_steps,
            max_subagent_steps,
            max_turn_tokens,
            max_running_subagents,
            max_session_tokens,
            subagent_worktrees,
            project_notes,
            session_history,
            notes_review,
            prompt_cache_keepalive,
            max_tool_result_bytes,
            context_limits,
            first_call_tool_choice,
            context,
            fast_mode,
            service_tier,
            provider_order,
            provider_strict,
            slash_menu_categories,
            collapse_tool_calls,
            auto_upgrade,
            update_channel,
            theme,
            startup_scrollback,
            prompt_history_enabled,
            effort,
            review_model,
            statusline_context,
            statusline_session,
            statusline_workspace,
            statusline_plan,
            session_titles,
            notification_turn_end,
            notification_attention_required,
            notification_max,
            permission_rules,
            skill_symlink_authorities,
            language_servers,
            language_server_timings,
            workspace_language_servers,
            language_server_approvals,
            checks,
        } = incoming;

        self.models.merge(models)?;
        if let Some(providers) = providers {
            self.providers = Some(providers);
        }
        self.provider = provider.or(self.provider);
        self.permission_mode = permission_mode.or(self.permission_mode);
        self.credential_source = credential_source.or(self.credential_source);
        self.yolo_acknowledged = yolo_acknowledged.or(self.yolo_acknowledged);
        self.max_agent_steps = max_agent_steps.or(self.max_agent_steps);
        self.max_subagent_steps = max_subagent_steps.or(self.max_subagent_steps);
        self.max_turn_tokens = max_turn_tokens.or(self.max_turn_tokens);
        self.max_running_subagents = max_running_subagents.or(self.max_running_subagents);
        self.max_session_tokens = max_session_tokens.or(self.max_session_tokens);
        self.subagent_worktrees = subagent_worktrees.or(self.subagent_worktrees);
        self.project_notes = project_notes.or(self.project_notes);
        self.session_history = session_history.or(self.session_history);
        self.notes_review = notes_review.or(self.notes_review);
        self.prompt_cache_keepalive = prompt_cache_keepalive.or(self.prompt_cache_keepalive);
        self.max_tool_result_bytes = max_tool_result_bytes.or(self.max_tool_result_bytes);
        self.context_limits.merge(&context_limits);
        self.first_call_tool_choice = first_call_tool_choice.or(self.first_call_tool_choice.take());
        self.context = context.or(self.context);
        self.fast_mode = fast_mode.or(self.fast_mode);
        self.service_tier = service_tier.or(self.service_tier);
        self.provider_order = provider_order.or_else(|| self.provider_order.take());
        self.provider_strict = provider_strict.or(self.provider_strict);
        self.slash_menu_categories = slash_menu_categories.or(self.slash_menu_categories);
        self.collapse_tool_calls = collapse_tool_calls.or(self.collapse_tool_calls);
        self.auto_upgrade = auto_upgrade.or(self.auto_upgrade);
        self.update_channel = update_channel.or(self.update_channel);
        self.theme = theme.or_else(|| self.theme.take());
        self.startup_scrollback = startup_scrollback.or(self.startup_scrollback);
        self.prompt_history_enabled = prompt_history_enabled.or(self.prompt_history_enabled);
        self.effort = effort.or(self.effort.take());
        self.review_model = review_model.or(self.review_model.take());
        self.statusline_context = statusline_context.or(self.statusline_context);
        self.statusline_session = statusline_session.or(self.statusline_session);
        self.statusline_workspace = statusline_workspace.or(self.statusline_workspace);
        self.statusline_plan = statusline_plan.or(self.statusline_plan);
        self.session_titles = session_titles.or(self.session_titles);
        self.notification_turn_end = notification_turn_end.or(self.notification_turn_end);
        self.notification_attention_required = notification_attention_required.or(self.notification_attention_required);
        self.notification_max = notification_max.or(self.notification_max);
        self.permission_rules = permission_rules.or(self.permission_rules.take());
        self.skill_symlink_authorities = skill_symlink_authorities.or(self.skill_symlink_authorities.take());
        self.language_servers = language_servers.or(self.language_servers.take());
        self.language_server_timings = language_server_timings.or(self.language_server_timings);
        self.workspace_language_servers = workspace_language_servers.or(self.workspace_language_servers.take());
        self.language_server_approvals = language_server_approvals.or(self.language_server_approvals.take());
        self.checks = checks.or(self.checks.take());
        Ok(())
    }

    /// Every limit in force, once this file and this run have both spoken.
    ///
    /// A flag on the command line outranks anything a file said, which is why
    /// it is applied second and not merged in with the rest.
    #[must_use]
    pub fn resolve_context_limits(&self, command_line: &[LimitOverride]) -> Limits {
        let mut limits = Limits::default();
        limits.apply(&self.context_limits);
        limits.apply_command_line(command_line);
        limits
    }

    /// The gateway routing every stated layer adds up to.
    #[must_use]
    pub fn provider_routing(&self) -> ProviderRouting {
        ProviderRouting::new(
            self.provider_order.clone().unwrap_or_default(),
            self.provider_strict.unwrap_or(false),
        )
    }

    /// Selects direct TypeSafe authority only when the reviewer model selects Jev.
    #[must_use]
    pub fn review_backend_with_environment(&self, environment: &dyn Environment) -> ReviewBackend {
        match self.review_backend() {
            ReviewBackend::GatewayEvaluationJev => TypeSafeReviewAccount::from_environment(environment)
                .map_or(ReviewBackend::GatewayEvaluationJev, ReviewBackend::DirectTypeSafeJev),
            backend => backend,
        }
    }

    /// Resolves the configured model into a transport-safe reviewer backend.
    #[must_use]
    pub fn review_backend(&self) -> ReviewBackend {
        let selected = self
            .review_model
            .as_ref()
            .map_or(DEFAULT_REVIEW_MODEL, SettingsModel::as_str);
        if matches!(selected, "typesafeai/jev" | "typesafe-ai/jev") {
            ReviewBackend::GatewayEvaluationJev
        } else {
            ReviewBackend::GatewayChat(ModelId::new(selected).expect("settings model validation accepts model ids"))
        }
    }
}

/// Reads `TROGONAI_AGENT_PROVIDER` from the process environment when set and non-empty.
#[must_use]
pub fn provider_env_override(environment: &dyn Environment) -> Option<String> {
    let raw = environment.var("TROGONAI_AGENT_PROVIDER")?;
    let trimmed = raw.trim_matches(ENV_PADDING);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Applies the non-empty, valid `TROGONAI_AGENT_REVIEW_MODEL` process override.
pub fn apply_review_model_env_override(settings: &mut Settings, environment: &dyn Environment) {
    let Some(raw) = environment.var("TROGONAI_AGENT_REVIEW_MODEL") else {
        return;
    };
    let trimmed = raw.trim_matches(ENV_PADDING);
    if let Ok(model) = SettingsModel::new(trimmed) {
        settings.review_model = Some(model);
    }
}

/// Applies valid `TROGONAI_AGENT_PROVIDER_ORDER` and `TROGONAI_AGENT_PROVIDER_STRICT` process overrides.
///
/// A value that does not read is ignored rather than refusing the launch, the
/// same as `TROGONAI_AGENT_REVIEW_MODEL`; a blank order states nothing.
pub fn apply_provider_routing_env_override(settings: &mut Settings, environment: &dyn Environment) {
    if let Some(raw) = environment.var("TROGONAI_AGENT_PROVIDER_ORDER")
        && let Ok(Some(order)) = ProviderOrder::parse_list(&raw)
    {
        settings.provider_order = Some(order);
    }
    if let Some(raw) = environment.var("TROGONAI_AGENT_PROVIDER_STRICT")
        && let Some(strict) = env_bool(raw.trim_matches(ENV_PADDING))
    {
        settings.provider_strict = Some(strict);
    }
}

fn env_bool(raw: &str) -> Option<bool> {
    const YES: [&str; 4] = ["1", "true", "on", "yes"];
    const NO: [&str; 4] = ["0", "false", "off", "no"];
    if YES.iter().any(|word| raw.eq_ignore_ascii_case(word)) {
        Some(true)
    } else if NO.iter().any(|word| raw.eq_ignore_ascii_case(word)) {
        Some(false)
    } else {
        None
    }
}

/// Applies `TROGONAI_AGENT_PROVIDER` and binds the selected route against configured providers.
pub fn resolve_provider_selection(
    settings: &mut Settings,
    environment: &dyn Environment,
) -> Result<(), ProviderResolveError> {
    if let Some(raw) = provider_env_override(environment) {
        settings.provider = Some(ProviderId::parse(&raw).ok_or(ProviderResolveError::InvalidProvider)?);
    }
    if let Some(provider) = settings.provider {
        let empty = Registry::default();
        let registry = settings.providers.as_ref().unwrap_or(&empty);
        settings.provider = Some(provider.bind(registry)?);
    }
    Ok(())
}

/// Marks the active provider as coming from a process override.
pub fn apply_process_provider_override(sources: &mut ConfigSources) {
    sources.state_provider(ConfigSource::ProcessOverride);
}

#[cfg(test)]
mod tests;
